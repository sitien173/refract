"""Tests for provider quota probes, normalization, and caching."""

from __future__ import annotations

import http.client
import io
import json
import os
import subprocess
import threading
import urllib.request
import urllib.response
from importlib import metadata
from pathlib import Path
from typing import Any, Self
from urllib.error import HTTPError, URLError

import pytest

from refract import quotas
from refract.config.models import RemoteHostConfig
from refract.remote.transport import RemoteError

FIXTURES_DIR = Path(__file__).parent / "fixtures" / "quotas"
_REAL_RUN_AGY_USAGE = quotas._run_agy_usage


class _FakeUrlResponse(urllib.response.addinfourl):
    msg: str


def _make_urllib_response(
    url: str,
    *,
    code: int,
    msg: str,
    body: bytes = b"",
    location: str | None = None,
) -> _FakeUrlResponse:
    headers = http.client.HTTPMessage()
    if location is not None:
        headers["Location"] = location
    resp = _FakeUrlResponse(io.BytesIO(body), headers, url, code=code)
    resp.msg = msg
    return resp


def _make_http_error(
    url: str,
    code: int,
    msg: str,
    body: bytes = b"",
) -> HTTPError:
    return HTTPError(url, code, msg, http.client.HTTPMessage(), io.BytesIO(body))


def _headers_lower(request: urllib.request.Request) -> dict[str, str]:
    return {k.lower(): v for k, v in request.header_items()}


# --- Task 1: test isolation and fixtures ---------------------------------


def test_conftest_blocks_quotas_open_by_default() -> None:
    req = urllib.request.Request("https://example.invalid/usage")
    with pytest.raises(AssertionError):
        quotas._open(req, 1.0)


def test_conftest_blocks_agy_usage_by_default() -> None:
    with pytest.raises(AssertionError):
        quotas._run_agy_usage()


def test_run_agy_usage_delegates_to_run_agy_command_with_json_flag(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: dict[str, object] = {}

    def fake_run_agy_command(
        args: tuple[str, ...], *, timeout_s: float
    ) -> tuple[int, str, str]:
        seen["args"] = tuple(args)
        seen["timeout_s"] = timeout_s
        return 0, "{}", ""

    monkeypatch.setattr(quotas, "run_agy_command", fake_run_agy_command)
    assert _REAL_RUN_AGY_USAGE() == (0, "{}", "")
    assert seen == {"args": ("usage", "--json"), "timeout_s": quotas.AGY_USAGE_TIMEOUT_S}


def test_conftest_clears_provider_home_env_vars() -> None:
    assert os.environ.get("CLAUDE_CONFIG_DIR") is None
    assert os.environ.get("CODEX_HOME") is None
    assert os.environ.get("REFRACT_QUOTA_PROBE") is None


@pytest.mark.parametrize(
    "filename",
    [
        "claude_usage.json",
        "codex_usage.json",
        "antigravity_usage.json",
    ],
    ids=["claude", "codex", "antigravity"],
)
def test_quota_fixture_files_are_valid_json_objects(filename: str) -> None:
    path = FIXTURES_DIR / filename
    assert path.is_file()
    data = json.loads(path.read_text(encoding="utf-8"))
    assert isinstance(data, dict)
    assert data


# --- Task 2: credentials, requests, user-agent, redirect & proxy rules ---


def test_constants_and_timeouts() -> None:
    assert quotas.PROVIDERS == ("claude", "codex", "antigravity")
    assert quotas.CACHE_TTL_S == 300.0
    assert quotas.REFRESH_MIN_INTERVAL_S == 10.0
    assert quotas.REMOTE_TIMEOUT_S == 5.0
    assert quotas.AGY_USAGE_TIMEOUT_S == 20.0
    assert not hasattr(quotas, "LOOPBACK_TIMEOUT_S")
    assert "LOOPBACK_TIMEOUT_S" not in quotas.__all__
    assert "AGY_USAGE_TIMEOUT_S" in quotas.__all__
    assert "REFRESH_MIN_INTERVAL_S" in quotas.__all__


def test_user_agent_uses_package_version(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(quotas.metadata, "version", lambda _name: "4.1.4")
    assert quotas._user_agent() == "refract/4.1.4"


def test_user_agent_falls_back_to_unknown_on_failure(monkeypatch: pytest.MonkeyPatch) -> None:
    def missing(_name: str) -> str:
        raise metadata.PackageNotFoundError("refract")

    monkeypatch.setattr(quotas.metadata, "version", missing)
    assert quotas._user_agent() == "refract/unknown"


def test_claude_credentials_default_home_and_env_override(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert quotas._read_claude_credentials() is None

    default_dir = Path.home() / ".claude"
    default_dir.mkdir(parents=True)
    (default_dir / ".credentials.json").write_text(
        json.dumps({"claudeAiOauth": {"accessToken": "tok-default"}}),
        encoding="utf-8",
    )
    assert quotas._read_claude_credentials() == "tok-default"

    override_dir = tmp_path / "custom-claude"
    override_dir.mkdir()
    (override_dir / ".credentials.json").write_text(
        json.dumps({"claudeAiOauth": {"accessToken": "tok-override"}}),
        encoding="utf-8",
    )
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(override_dir))
    assert quotas._read_claude_credentials() == "tok-override"


def test_claude_credentials_ignores_cookie_file_and_corrupt_json(tmp_path: Path) -> None:
    claude_dir = Path.home() / ".claude"
    claude_dir.mkdir(parents=True)
    (claude_dir / "quota_tracker_creds.json").write_text(
        json.dumps({"session_key": "sk-cookie-ignored"}),
        encoding="utf-8",
    )
    assert quotas._read_claude_credentials() is None

    (claude_dir / ".credentials.json").write_text("{not json", encoding="utf-8")
    assert quotas._read_claude_credentials() is None


def test_codex_credentials_default_home_and_env_override(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert quotas._read_codex_credentials() is None

    default_dir = Path.home() / ".codex"
    default_dir.mkdir(parents=True)
    (default_dir / "auth.json").write_text(
        json.dumps({"tokens": {"access_token": "codex-tok", "account_id": "acct-1"}}),
        encoding="utf-8",
    )
    assert quotas._read_codex_credentials() == ("codex-tok", "acct-1")

    override_dir = tmp_path / "custom-codex"
    override_dir.mkdir()
    (override_dir / "auth.json").write_text(
        json.dumps({"tokens": {"access_token": "codex-tok-2"}}),
        encoding="utf-8",
    )
    monkeypatch.setenv("CODEX_HOME", str(override_dir))
    assert quotas._read_codex_credentials() == ("codex-tok-2", None)


def test_request_builders_set_expected_urls_headers_and_no_browser_ua(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(quotas.metadata, "version", lambda _name: "4.1.4")

    claude_req = quotas._build_claude_request("tok-claude")
    claude_headers = _headers_lower(claude_req)
    assert claude_req.full_url == "https://api.anthropic.com/api/oauth/usage"
    assert claude_req.get_method() == "GET"
    assert claude_headers["authorization"] == "Bearer tok-claude"
    assert claude_headers["anthropic-beta"] == "oauth-2025-04-20"
    assert claude_headers["user-agent"] == "refract/4.1.4"

    codex_req = quotas._build_codex_request("tok-codex", "acct-42")
    codex_headers = _headers_lower(codex_req)
    assert codex_req.full_url == "https://chatgpt.com/backend-api/wham/usage"
    assert codex_req.get_method() == "GET"
    assert codex_headers["authorization"] == "Bearer tok-codex"
    assert codex_headers["chatgpt-account-id"] == "acct-42"
    assert codex_headers["user-agent"] == "refract/4.1.4"

    codex_no_acct = quotas._build_codex_request("tok-codex", None)
    assert "chatgpt-account-id" not in _headers_lower(codex_no_acct)


@pytest.mark.parametrize("code", [301, 302, 303, 307, 308])
def test_opener_refuses_every_redirect_without_second_request(
    monkeypatch: pytest.MonkeyPatch, code: int
) -> None:
    calls = 0

    def fake_https_open(
        _self: urllib.request.HTTPSHandler, req: urllib.request.Request
    ) -> Any:
        nonlocal calls
        calls += 1
        return _make_urllib_response(
            req.full_url,
            code=code,
            msg="Found",
            location="https://other.example/capture",
        )

    monkeypatch.setattr(urllib.request.HTTPSHandler, "https_open", fake_https_open)
    req = urllib.request.Request("https://api.anthropic.com/api/oauth/usage")
    opener = quotas._build_opener()
    with pytest.raises(quotas._RedirectRefusedError):
        opener.open(req, timeout=1.0)
    assert calls == 1


def test_opener_uses_system_proxy_for_remote(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("HTTP_PROXY", "http://proxy.example:8080")
    monkeypatch.setenv("HTTPS_PROXY", "http://proxy.example:8443")

    remote_opener = quotas._build_opener()
    remote_proxy_handlers = [
        h for h in remote_opener.handlers if isinstance(h, urllib.request.ProxyHandler)
    ]
    assert remote_proxy_handlers
    assert any(handler.proxies for handler in remote_proxy_handlers)


# --- Task 3: parsers, status mapping, and secret hygiene -----------------


class _FakeResponse:
    def __init__(self, body: bytes) -> None:
        self._body = body

    def read(self, size: int = -1) -> bytes:
        return self._body if size < 0 else self._body[:size]

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_args: object) -> None:
        return None


def _load_fixture_bytes(filename: str) -> bytes:
    return (FIXTURES_DIR / filename).read_bytes()


def _load_fixture_text(filename: str) -> str:
    return (FIXTURES_DIR / filename).read_text(encoding="utf-8")


def _write_claude_login(token: str = "fake-claude-token") -> Path:
    claude_dir = Path.home() / ".claude"
    claude_dir.mkdir(parents=True, exist_ok=True)
    path = claude_dir / ".credentials.json"
    path.write_text(
        json.dumps({"claudeAiOauth": {"accessToken": token}}),
        encoding="utf-8",
    )
    return path


def _write_codex_login(
    access_token: str = "fake-codex-token",
    account_id: str | None = "acct-fake",
) -> Path:
    codex_dir = Path.home() / ".codex"
    codex_dir.mkdir(parents=True, exist_ok=True)
    tokens: dict[str, str] = {"access_token": access_token}
    if account_id is not None:
        tokens["account_id"] = account_id
    path = codex_dir / "auth.json"
    path.write_text(json.dumps({"tokens": tokens}), encoding="utf-8")
    return path


ENTRY_KEYS = {"id", "label", "status", "stale", "fetched_at", "hint", "windows"}
WINDOW_KEYS = {"id", "label", "used_percent", "window_minutes", "resets_at"}


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("weekly", 10080),
        ("WEEKLY", 10080),
        ("daily", 1440),
        ("monthly", 43200),
        ("5h", 300),
        ("30m", 30),
        (None, None),
        ("", None),
        ("unrecognized", None),
    ],
    ids=["weekly", "WEEKLY", "daily", "monthly", "5h", "30m", "none", "empty", "unknown"],
)
def test_window_to_minutes_matches_reference(raw: str | None, expected: int | None) -> None:
    assert quotas._window_to_minutes(raw) == expected


def test_probe_claude_parses_fixture_and_keeps_unknown_buckets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login("claude-tok-1")
    seen: list[tuple[urllib.request.Request, float]] = []

    def fake_open(req: urllib.request.Request, timeout: float) -> _FakeResponse:
        seen.append((req, timeout))
        return _FakeResponse(_load_fixture_bytes("claude_usage.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    entry = quotas._probe_provider("claude")

    assert set(entry.keys()) == ENTRY_KEYS
    assert entry["id"] == "claude"
    assert entry["label"] == "Claude"
    assert entry["status"] == "ok"
    assert entry["stale"] is False
    assert isinstance(entry["fetched_at"], str)
    assert entry["hint"] is None
    assert len(seen) == 1
    assert seen[0][1] == quotas.REMOTE_TIMEOUT_S

    windows = entry["windows"]
    assert isinstance(windows, list)
    assert len(windows) == 3
    for w in windows:
        assert set(w.keys()) == WINDOW_KEYS

    by_id = {w["id"]: w for w in windows}
    assert by_id["five_hour"] == {
        "id": "five_hour",
        "label": "5h",
        "used_percent": 22.0,
        "window_minutes": 300,
        "resets_at": "2026-05-09T19:10:00.814908+00:00",
    }
    assert by_id["seven_day"] == {
        "id": "seven_day",
        "label": "weekly",
        "used_percent": 43.0,
        "window_minutes": 10080,
        "resets_at": "2026-05-13T05:00:00.814930+00:00",
    }
    assert by_id["seven_day_omelette"] == {
        "id": "seven_day_omelette",
        "label": "seven_day_omelette",
        "used_percent": 85.0,
        "window_minutes": None,
        "resets_at": "2026-05-13T05:00:00.814944+00:00",
    }
    assert "seven_day_opus" not in by_id
    assert "extra_usage" not in by_id


def test_probe_codex_parses_fixture_and_epoch_resets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_codex_login("codex-tok-1", "acct-99")
    seen: list[tuple[urllib.request.Request, float]] = []

    def fake_open(req: urllib.request.Request, timeout: float) -> _FakeResponse:
        seen.append((req, timeout))
        return _FakeResponse(_load_fixture_bytes("codex_usage.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    entry = quotas._probe_provider("codex")

    assert set(entry.keys()) == ENTRY_KEYS
    assert entry["id"] == "codex"
    assert entry["label"] == "Codex"
    assert entry["status"] == "ok"
    assert entry["stale"] is False
    assert entry["hint"] is None
    assert len(seen) == 1
    assert seen[0][1] == quotas.REMOTE_TIMEOUT_S

    windows = entry["windows"]
    assert isinstance(windows, list)
    assert len(windows) == 2
    assert windows[0] == {
        "id": "primary",
        "label": "5h",
        "used_percent": 1.0,
        "window_minutes": 300,
        "resets_at": "2026-05-09T16:16:42+00:00",
    }
    assert windows[1] == {
        "id": "secondary",
        "label": "weekly",
        "used_percent": 71.0,
        "window_minutes": 10080,
        "resets_at": "2026-05-12T18:33:04+00:00",
    }


def test_probe_antigravity_parses_usage_fixture_and_epoch_resets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[float] = []

    def fake_run_agy_usage(timeout_s: float = quotas.AGY_USAGE_TIMEOUT_S) -> tuple[int, str, str]:
        seen.append(timeout_s)
        return 0, _load_fixture_text("antigravity_usage.json"), ""

    monkeypatch.setattr(quotas, "_run_agy_usage", fake_run_agy_usage)
    entry = quotas._probe_provider("antigravity")

    assert set(entry.keys()) == ENTRY_KEYS
    assert entry["id"] == "antigravity"
    assert entry["label"] == "Antigravity"
    assert entry["status"] == "ok"
    assert entry["stale"] is False
    assert isinstance(entry["fetched_at"], str)
    assert entry["hint"] is None
    assert seen == [quotas.AGY_USAGE_TIMEOUT_S]

    windows = entry["windows"]
    assert isinstance(windows, list)
    assert len(windows) == 4
    for window in windows:
        assert set(window.keys()) == WINDOW_KEYS

    assert windows == [
        {
            "id": "gemini-weekly",
            "label": "Gemini Models weekly",
            "used_percent": 28.9966,
            "window_minutes": 10080,
            "resets_at": "2026-12-13T01:43:15Z",
        },
        {
            "id": "gemini-5h",
            "label": "Gemini Models 5h",
            "used_percent": 6.4634,
            "window_minutes": 300,
            "resets_at": "2026-12-08T19:37:58Z",
        },
        {
            "id": "3p-weekly",
            "label": "Claude and GPT models weekly",
            "used_percent": 0.0,
            "window_minutes": 10080,
            "resets_at": None,
        },
        {
            "id": "3p-5h",
            "label": "Claude and GPT models 5h",
            "used_percent": 0.0,
            "window_minutes": 300,
            "resets_at": None,
        },
    ]


def test_probe_antigravity_handles_fallbacks_clamping_resets_and_missing_ids(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    payload = {
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "buckets": [
                            {
                                "id": "gemini-pro",
                                "window": "daily",
                                "reset_time": "1970-01-01T00:00:01Z",
                            },
                            {
                                "id": "   ",
                                "window": "5h",
                                "remaining_fraction": 0.5,
                            },
                            {
                                "window": "weekly",
                                "remaining_fraction": 0.5,
                            },
                        ]
                    },
                    {
                        "name": "Edge Models",
                        "buckets": [
                            {
                                "id": "edge-nan",
                                "window": "30m",
                                "remaining_fraction": "NaN",
                                "reset_time": "not-a-timestamp",
                            },
                            {
                                "id": "edge-over",
                                "window": "5h",
                                "remaining_fraction": 1.5,
                                "reset_time": "1969-12-31T23:59:59Z",
                            },
                            {
                                "id": "edge-under",
                                "remaining_fraction": -0.25,
                                "reset_time": "1970-01-01T00:00:02Z",
                            },
                        ],
                    },
                ]
            },
        },
    }
    monkeypatch.setattr(
        quotas, "_run_agy_usage", lambda _timeout=20.0: (0, json.dumps(payload), "")
    )
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "ok"
    assert entry["windows"] == [
        {
            "id": "gemini-pro",
            "label": "gemini-pro",
            "used_percent": 100.0,
            "window_minutes": 1440,
            "resets_at": None,
        },
        {
            "id": "edge-nan",
            "label": "Edge Models 30m",
            "used_percent": 100.0,
            "window_minutes": 30,
            "resets_at": None,
        },
        {
            "id": "edge-over",
            "label": "Edge Models 5h",
            "used_percent": 0.0,
            "window_minutes": 300,
            "resets_at": None,
        },
        {
            "id": "edge-under",
            "label": "Edge Models",
            "used_percent": 100.0,
            "window_minutes": None,
            "resets_at": "1970-01-01T00:00:02Z",
        },
    ]


def test_disabled_env_var_skips_file_reads_and_network(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("REFRACT_QUOTA_PROBE", "0")

    def forbid_home() -> Path:
        raise AssertionError("Disabled probes must not read credential paths")

    monkeypatch.setattr(Path, "home", forbid_home)
    assert quotas.probing_enabled() is False

    for provider in quotas.PROVIDERS:
        entry = quotas._probe_provider(provider)
        assert set(entry.keys()) == ENTRY_KEYS
        assert entry["id"] == provider
        assert entry["status"] == "disabled"
        assert entry["stale"] is False
        assert entry["fetched_at"] is None
        assert entry["hint"] == "Quota probes are off"
        assert entry["windows"] == []


def test_no_login_status_and_macos_claude_keychain_hint(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(quotas.sys, "platform", "linux")
    claude_linux = quotas._probe_provider("claude")
    assert claude_linux["status"] == "no_login"
    assert claude_linux["hint"] == "Run `claude` once"
    assert "Keychain" not in str(claude_linux["hint"])

    monkeypatch.setattr(quotas.sys, "platform", "darwin")
    claude_macos = quotas._probe_provider("claude")
    assert claude_macos["status"] == "no_login"
    assert "claude" in str(claude_macos["hint"])
    assert "Keychain" in str(claude_macos["hint"])

    codex_missing = quotas._probe_provider("codex")
    assert codex_missing["status"] == "no_login"
    assert codex_missing["hint"] == "Run `codex` once"

    monkeypatch.setattr(quotas, "_run_agy_usage", lambda _timeout=20.0: None)
    agy_missing = quotas._probe_provider("antigravity")
    assert agy_missing["status"] == "no_login"
    assert agy_missing["hint"] == "Run `agy` once"


@pytest.mark.parametrize(
    ("returncode", "stdout", "stderr"),
    [
        (1, "", "You are not logged into Antigravity.\n"),
        (0, "You are not logged into Antigravity.\n", ""),
        (2, "ERROR: User NOT LOGGED IN", ""),
        (0, '{"status": "ERROR", "response": "Not logged in to Antigravity"}', ""),
    ],
    ids=["stderr-exit-1", "stdout-exit-0", "mixed-case-exit-2", "json-status-error"],
)
def test_antigravity_not_logged_in_output_maps_to_no_login(
    monkeypatch: pytest.MonkeyPatch,
    returncode: int,
    stdout: str,
    stderr: str,
) -> None:
    monkeypatch.setattr(
        quotas,
        "_run_agy_usage",
        lambda _timeout=20.0: (returncode, stdout, stderr),
    )
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "no_login"
    assert entry["hint"] == "Run `agy` once"
    assert entry["windows"] == []


def test_probe_antigravity_success_ignores_not_logged_in_in_group_or_bucket_name(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    payload = {
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Not logged in models",
                        "buckets": [
                            {
                                "id": "not-logged-in-5h",
                                "name": "not logged in bucket",
                                "window": "5h",
                                "remaining_fraction": 0.6,
                                "reset_time": "2026-12-09T12:00:00Z",
                            }
                        ],
                    }
                ]
            },
        },
    }
    monkeypatch.setattr(
        quotas, "_run_agy_usage", lambda _timeout=20.0: (0, json.dumps(payload), "")
    )
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "ok"
    assert entry["hint"] is None
    assert entry["windows"] == [
        {
            "id": "not-logged-in-5h",
            "label": "Not logged in models 5h",
            "used_percent": 40.0,
            "window_minutes": 300,
            "resets_at": "2026-12-09T12:00:00Z",
        }
    ]


def test_http_401_maps_to_login_expired(monkeypatch: pytest.MonkeyPatch) -> None:
    _write_claude_login()

    def fake_open(req: urllib.request.Request, _timeout: float) -> Any:
        raise _make_http_error(req.full_url, 401, "Unauthorized", b"secret body")

    monkeypatch.setattr(quotas, "_open", fake_open)
    entry = quotas._probe_provider("claude")
    assert entry["status"] == "login_expired"
    assert entry["hint"] == "Run `claude` once to refresh the login"
    assert entry["windows"] == []
    assert "secret body" not in json.dumps(entry)


def test_antigravity_timeout_maps_to_unavailable(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def raise_timeout(_timeout: float = 20.0) -> Any:
        raise subprocess.TimeoutExpired(
            ["agy", "usage", "--json"],
            20.0,
            output="raw-timeout-stdout",
            stderr="raw-timeout-stderr",
        )

    monkeypatch.setattr(quotas, "_run_agy_usage", raise_timeout)
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "unavailable"
    assert entry["hint"] == "agy usage timed out"
    assert entry["windows"] == []
    assert "raw-timeout" not in json.dumps(entry)


def test_antigravity_oserror_maps_to_error_without_leaking_message(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def raise_oserror(_timeout: float = 20.0) -> Any:
        raise OSError("cannot execute /secret/bin/agy")

    monkeypatch.setattr(quotas, "_run_agy_usage", raise_oserror)
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "error"
    assert entry["hint"] == "failed to run agy"
    assert entry["windows"] == []
    assert "/secret/bin/agy" not in json.dumps(entry)


def test_antigravity_nonzero_exit_maps_to_error_without_raw_output(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        quotas,
        "_run_agy_usage",
        lambda _timeout=20.0: (1, "raw-stdout-secret", "raw-stderr-secret"),
    )
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "error"
    assert entry["hint"] == "agy usage failed"
    assert entry["windows"] == []
    serialized = json.dumps(entry)
    assert "raw-stdout-secret" not in serialized
    assert "raw-stderr-secret" not in serialized


@pytest.mark.parametrize(
    "stdout",
    [
        "{not json raw-leak",
        "[]",
        "null",
        json.dumps({"status": "ERROR", "response": "raw-leak", "command": {"data": {"groups": []}}}),
        json.dumps({"command": {"data": {"groups": []}}}),
        json.dumps({"status": "SUCCESS"}),
        json.dumps({"status": "SUCCESS", "command": {}}),
        json.dumps({"status": "SUCCESS", "command": {"data": {}}}),
        json.dumps({"status": "SUCCESS", "command": {"data": {"groups": {}}}}),
    ],
    ids=[
        "invalid-json",
        "list",
        "null",
        "status-not-success",
        "missing-status",
        "missing-command",
        "missing-data",
        "missing-groups",
        "non-list-groups",
    ],
)
def test_antigravity_invalid_json_or_schema_maps_to_error(
    monkeypatch: pytest.MonkeyPatch,
    stdout: str,
) -> None:
    monkeypatch.setattr(quotas, "_run_agy_usage", lambda _timeout=20.0: (0, stdout, ""))
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "error"
    assert entry["hint"] == "invalid response"
    assert entry["windows"] == []
    assert "raw-leak" not in json.dumps(entry)


@pytest.mark.parametrize(
    ("exc_factory", "expected_hint"),
    [
        (lambda _url: TimeoutError("timed out"), "timeout"),
        (lambda _url: quotas._RedirectRefusedError(302), "redirect"),
        (
            lambda url: _make_http_error(url, 429, "Too Many Requests", b"raw-body-leak"),
            "HTTP 429",
        ),
        (
            lambda url: _make_http_error(url, 503, "Unavailable", b"raw-body-leak"),
            "HTTP 503",
        ),
    ],
    ids=["timeout", "redirect", "http-429", "http-503"],
)
def test_probe_failures_map_to_error_with_fixed_hints(
    monkeypatch: pytest.MonkeyPatch,
    exc_factory: Any,
    expected_hint: str,
) -> None:
    _write_claude_login()

    def fake_open(req: urllib.request.Request, _timeout: float) -> Any:
        raise exc_factory(req.full_url)

    monkeypatch.setattr(quotas, "_open", fake_open)
    entry = quotas._probe_provider("claude")
    assert entry["status"] == "error"
    assert entry["hint"] == expected_hint
    assert entry["windows"] == []
    assert "raw-body-leak" not in json.dumps(entry)


@pytest.mark.parametrize(
    "body",
    [b"{not json", b"[]", b"null", b'{"other": "no rate_limit"}'],
    ids=["invalid-json", "list", "null", "missing-rate-limit"],
)
def test_codex_parse_failures_map_to_error(
    monkeypatch: pytest.MonkeyPatch, body: bytes
) -> None:
    _write_codex_login()
    monkeypatch.setattr(quotas, "_open", lambda _req, _timeout: _FakeResponse(body))
    entry = quotas._probe_provider("codex")
    assert entry["status"] == "error"
    assert entry["hint"] == "invalid response"
    assert entry["windows"] == []


def test_oversized_response_maps_to_error(monkeypatch: pytest.MonkeyPatch) -> None:
    _write_claude_login()
    oversized = b"{" + (b" " * (quotas.MAX_RESPONSE_BYTES + 10)) + b"}"
    monkeypatch.setattr(quotas, "_open", lambda _req, _timeout: _FakeResponse(oversized))
    entry = quotas._probe_provider("claude")
    assert entry["status"] == "error"
    assert entry["hint"] == "response too large"
    assert entry["windows"] == []


# --- Task 4: QuotaMonitor caching, stale state, locking, and logging -----


def test_monitor_caches_ok_for_ttl_and_reprobes_after_expiry(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login()
    now = [100.0]
    calls = 0

    def fake_open(_req: urllib.request.Request, _timeout: float) -> _FakeResponse:
        nonlocal calls
        calls += 1
        return _FakeResponse(_load_fixture_bytes("claude_usage.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: now[0])

    first = monitor.read("claude")
    assert first["status"] == "ok"
    assert first["stale"] is False
    assert calls == 1

    now[0] = 399.9
    second = monitor.read("claude")
    assert second == first
    assert calls == 1

    now[0] = 400.0
    third = monitor.read("claude")
    assert third["status"] == "ok"
    assert calls == 2


def test_monitor_force_bypasses_ttl_but_honors_min_refresh_interval(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login()
    now = [100.0]
    calls = 0

    def fake_open(_req: urllib.request.Request, _timeout: float) -> _FakeResponse:
        nonlocal calls
        calls += 1
        payload = {
            "five_hour": {
                "utilization": float(calls * 10),
                "resets_at": "2026-12-08T15:00:00+00:00",
            }
        }
        return _FakeResponse(json.dumps(payload).encode("utf-8"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: now[0])

    first = monitor.read("claude")
    assert first["status"] == "ok"
    assert first["windows"] == [
        {
            "id": "five_hour",
            "label": "5h",
            "used_percent": 10.0,
            "window_minutes": 300,
            "resets_at": "2026-12-08T15:00:00+00:00",
        }
    ]
    assert calls == 1

    # Forced reads younger than REFRESH_MIN_INTERVAL_S return cached entry.
    now[0] = 109.9
    within_floor = monitor.read("claude", force=True)
    assert within_floor == first
    assert calls == 1

    # Forced read at REFRESH_MIN_INTERVAL_S bypasses the 300 s cache TTL.
    now[0] = 110.0
    refreshed = monitor.read("claude", force=True)
    assert calls == 2
    assert refreshed["windows"] == [
        {
            "id": "five_hour",
            "label": "5h",
            "used_percent": 20.0,
            "window_minutes": 300,
            "resets_at": "2026-12-08T15:00:00+00:00",
        }
    ]

    # Another forced read within 10 s of the forced probe reuses the new cache.
    now[0] = 115.0
    assert monitor.read("claude", force=True) == refreshed
    assert calls == 2

    # Normal read within 300 s of the forced probe still uses the cache.
    now[0] = 125.0
    assert monitor.read("claude") == refreshed
    assert calls == 2

    # Forced read at >= 10 s after the previous forced probe probes again.
    refreshed_again = monitor.read("claude", force=True)
    assert calls == 3
    assert refreshed_again["windows"] == [
        {
            "id": "five_hour",
            "label": "5h",
            "used_percent": 30.0,
            "window_minutes": 300,
            "resets_at": "2026-12-08T15:00:00+00:00",
        }
    ]


def test_monitor_force_preserves_stale_windows_and_respects_disabled(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login()
    now = [0.0]
    calls = 0
    fail = [False]

    def fake_open(req: urllib.request.Request, _timeout: float) -> Any:
        nonlocal calls
        calls += 1
        if fail[0]:
            raise _make_http_error(req.full_url, 503, "Unavailable", b"down")
        return _FakeResponse(_load_fixture_bytes("claude_usage.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: now[0])

    good = monitor.read("claude")
    assert good["status"] == "ok"
    assert calls == 1

    fail[0] = True
    now[0] = 15.0
    stale = monitor.read("claude", force=True)
    assert calls == 2
    assert stale["status"] == "error"
    assert stale["stale"] is True
    assert stale["hint"] == "HTTP 503"
    assert stale["windows"] == good["windows"]
    assert stale["fetched_at"] == good["fetched_at"]

    # Another forced read within 10 s of the failed forced probe does not re-probe.
    now[0] = 20.0
    assert monitor.read("claude", force=True) == stale
    assert calls == 2

    # Disabled env var still returns disabled on forced reads without probing.
    monkeypatch.setenv("REFRACT_QUOTA_PROBE", "0")
    now[0] = 100.0
    disabled = monitor.read("claude", force=True)
    assert disabled["status"] == "disabled"
    assert disabled["hint"] == "Quota probes are off"
    assert disabled["windows"] == []
    assert calls == 2


def test_monitor_caches_errors_for_ttl_and_logs_warning_once(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    _write_claude_login()
    now = [10.0]
    calls = 0

    def fake_open(_req: urllib.request.Request, _timeout: float) -> Any:
        nonlocal calls
        calls += 1
        raise TimeoutError("timed out")

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: now[0])

    with caplog.at_level("WARNING", logger="refract.quotas"):
        first = monitor.read("claude")
        now[0] = 40.0
        second = monitor.read("claude")
        now[0] = 310.0
        third = monitor.read("claude")

    assert first["status"] == "error"
    assert first["hint"] == "timeout"
    assert second == first
    assert third["status"] == "error"
    assert calls == 2
    assert len(caplog.records) == 2
    for record in caplog.records:
        assert record.levelname == "WARNING"
        assert "claude" in record.getMessage()
        assert "error" in record.getMessage()
        assert "timeout" not in record.getMessage()
        assert getattr(record, "event", None) == "quotas.probe_failed"


def test_monitor_stale_keeps_last_good_windows_and_fetched_at_and_recovers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cred_path = _write_claude_login()
    now = [0.0]
    mode = ["ok"]

    def fake_open(req: urllib.request.Request, _timeout: float) -> Any:
        if mode[0] == "ok":
            return _FakeResponse(_load_fixture_bytes("claude_usage.json"))
        if mode[0] == "503":
            raise _make_http_error(req.full_url, 503, "Unavailable", b"down")
        if mode[0] == "401":
            raise _make_http_error(req.full_url, 401, "Unauthorized", b"expired")
        return _FakeResponse(
            json.dumps(
                {"five_hour": {"utilization": 99.0, "resets_at": "2026-12-08T15:00:00+00:00"}}
            ).encode("utf-8")
        )

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: now[0])

    good = monitor.read("claude")
    assert good["status"] == "ok"
    assert good["stale"] is False
    good_windows = good["windows"]
    good_fetched_at = good["fetched_at"]
    assert isinstance(good_fetched_at, str)
    assert isinstance(good_windows, list) and len(good_windows) == 3

    # Failure after success -> error with stale=True and old windows + fetched_at.
    now[0] = 301.0
    mode[0] = "503"
    stale_err = monitor.read("claude")
    assert stale_err["status"] == "error"
    assert stale_err["stale"] is True
    assert stale_err["hint"] == "HTTP 503"
    assert stale_err["windows"] == good_windows
    assert stale_err["fetched_at"] == good_fetched_at

    # Expired login after success -> login_expired with stale=True and old windows.
    now[0] = 602.0
    mode[0] = "401"
    stale_expired = monitor.read("claude")
    assert stale_expired["status"] == "login_expired"
    assert stale_expired["stale"] is True
    assert stale_expired["hint"] == "Run `claude` once to refresh the login"
    assert stale_expired["windows"] == good_windows
    assert stale_expired["fetched_at"] == good_fetched_at

    # Missing login after success -> no_login with stale=True and old windows.
    now[0] = 903.0
    cred_path.unlink()
    stale_no_login = monitor.read("claude")
    assert stale_no_login["status"] == "no_login"
    assert stale_no_login["stale"] is True
    assert stale_no_login["windows"] == good_windows
    assert stale_no_login["fetched_at"] == good_fetched_at

    # Recovery -> fresh ok reading clears stale flag.
    _write_claude_login()
    now[0] = 1204.0
    mode[0] = "recovered"
    recovered = monitor.read("claude")
    assert recovered["status"] == "ok"
    assert recovered["stale"] is False
    assert recovered["hint"] is None
    assert recovered["windows"] == [
        {
            "id": "five_hour",
            "label": "5h",
            "used_percent": 99.0,
            "window_minutes": 300,
            "resets_at": "2026-12-08T15:00:00+00:00",
        }
    ]


def test_monitor_antigravity_stale_windows_after_failure_and_recovery(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    now = [0.0]
    mode = ["ok"]

    def fake_run_agy_usage(_timeout: float = 20.0) -> tuple[int, str, str] | None:
        if mode[0] == "ok":
            return 0, _load_fixture_text("antigravity_usage.json"), ""
        if mode[0] == "timeout":
            raise subprocess.TimeoutExpired(["agy", "usage", "--json"], 20.0)
        if mode[0] == "error":
            return 1, "", "backend error raw-secret"
        if mode[0] == "no_login":
            return 1, "", "You are not logged into Antigravity."
        recovered_payload = {
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "id": "gemini-5h",
                                    "window": "5h",
                                    "remaining_fraction": 0.25,
                                    "reset_time": "2026-12-09T02:00:00Z",
                                }
                            ],
                        }
                    ]
                },
            },
        }
        return 0, json.dumps(recovered_payload), ""

    monkeypatch.setattr(quotas, "_run_agy_usage", fake_run_agy_usage)
    monitor = quotas.QuotaMonitor(clock=lambda: now[0])

    good = monitor.read("antigravity")
    assert good["status"] == "ok"
    assert good["stale"] is False
    good_windows = good["windows"]
    good_fetched_at = good["fetched_at"]
    assert isinstance(good_fetched_at, str)
    assert isinstance(good_windows, list) and len(good_windows) == 4

    now[0] = 301.0
    mode[0] = "timeout"
    stale_timeout = monitor.read("antigravity")
    assert stale_timeout["status"] == "unavailable"
    assert stale_timeout["stale"] is True
    assert stale_timeout["hint"] == "agy usage timed out"
    assert stale_timeout["windows"] == good_windows
    assert stale_timeout["fetched_at"] == good_fetched_at

    now[0] = 602.0
    mode[0] = "error"
    stale_error = monitor.read("antigravity")
    assert stale_error["status"] == "error"
    assert stale_error["stale"] is True
    assert stale_error["hint"] == "agy usage failed"
    assert stale_error["windows"] == good_windows
    assert stale_error["fetched_at"] == good_fetched_at
    assert "raw-secret" not in json.dumps(stale_error)

    now[0] = 903.0
    mode[0] = "no_login"
    stale_no_login = monitor.read("antigravity")
    assert stale_no_login["status"] == "no_login"
    assert stale_no_login["stale"] is True
    assert stale_no_login["hint"] == "Run `agy` once"
    assert stale_no_login["windows"] == good_windows
    assert stale_no_login["fetched_at"] == good_fetched_at

    now[0] = 1204.0
    mode[0] = "recovered"
    recovered = monitor.read("antigravity")
    assert recovered["status"] == "ok"
    assert recovered["stale"] is False
    assert recovered["hint"] is None
    assert recovered["windows"] == [
        {
            "id": "gemini-5h",
            "label": "Gemini Models 5h",
            "used_percent": 75.0,
            "window_minutes": 300,
            "resets_at": "2026-12-09T02:00:00Z",
        }
    ]


def test_monitor_single_flight_two_threads_cause_one_open_call(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login()
    entered = threading.Event()
    release = threading.Event()
    calls = 0
    calls_lock = threading.Lock()

    def fake_open(_req: urllib.request.Request, _timeout: float) -> _FakeResponse:
        nonlocal calls
        with calls_lock:
            calls += 1
        entered.set()
        assert release.wait(timeout=5.0)
        return _FakeResponse(_load_fixture_bytes("claude_usage.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: 100.0)
    results: list[dict[str, object]] = []
    errors: list[BaseException] = []

    def worker() -> None:
        try:
            results.append(monitor.read("claude"))
        except BaseException as exc:  # noqa: BLE001 - capture worker thread failure for assertion
            errors.append(exc)

    t1 = threading.Thread(target=worker)
    t2 = threading.Thread(target=worker)
    t1.start()
    assert entered.wait(timeout=5.0)
    t2.start()
    # Wait briefly so t2 blocks on the per-provider lock before releasing t1.
    threading.Event().wait(0.05)
    release.set()
    t1.join(timeout=5.0)
    t2.join(timeout=5.0)

    assert not errors
    assert calls == 1
    assert len(results) == 2
    assert results[0] == results[1]
    assert results[0]["status"] == "ok"


def test_monitor_per_provider_lock_does_not_block_other_providers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login()
    _write_codex_login()
    claude_entered = threading.Event()
    claude_release = threading.Event()

    def fake_open(req: urllib.request.Request, _timeout: float) -> _FakeResponse:
        if "anthropic.com" in req.full_url:
            claude_entered.set()
            assert claude_release.wait(timeout=5.0)
            return _FakeResponse(_load_fixture_bytes("claude_usage.json"))
        return _FakeResponse(_load_fixture_bytes("codex_usage.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    monitor = quotas.QuotaMonitor(clock=lambda: 50.0)
    claude_result: list[dict[str, object]] = []

    t = threading.Thread(target=lambda: claude_result.append(monitor.read("claude")))
    t.start()
    assert claude_entered.wait(timeout=5.0)

    codex_result = monitor.read("codex")
    assert codex_result["status"] == "ok"
    assert claude_result == []

    claude_release.set()
    t.join(timeout=5.0)
    assert len(claude_result) == 1
    assert claude_result[0]["status"] == "ok"


def test_monitor_disabled_does_not_read_files_or_return_cached_windows(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login()
    monkeypatch.setattr(
        quotas,
        "_open",
        lambda _req, _timeout: _FakeResponse(_load_fixture_bytes("claude_usage.json")),
    )
    monitor = quotas.QuotaMonitor(clock=lambda: 10.0)
    assert monitor.probing_enabled() is True
    assert monitor.read("claude")["status"] == "ok"

    monkeypatch.setenv("REFRACT_QUOTA_PROBE", "0")
    assert monitor.probing_enabled() is False

    def forbid_home() -> Path:
        raise AssertionError("Disabled monitor must not touch home directory")

    monkeypatch.setattr(Path, "home", forbid_home)
    disabled = monitor.read("claude")
    assert disabled["status"] == "disabled"
    assert disabled["stale"] is False
    assert disabled["fetched_at"] is None
    assert disabled["hint"] == "Quota probes are off"
    assert disabled["windows"] == []


def test_monitor_3xx_through_real_opener_returns_error_without_second_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_claude_login("tok-no-forward")
    calls = 0

    def fake_https_open(
        _self: urllib.request.HTTPSHandler, req: urllib.request.Request
    ) -> Any:
        nonlocal calls
        calls += 1
        return _make_urllib_response(
            req.full_url,
            code=302,
            msg="Found",
            location="https://evil.example/steal",
        )

    monkeypatch.setattr(urllib.request.HTTPSHandler, "https_open", fake_https_open)
    monkeypatch.setattr(
        quotas,
        "_open",
        lambda req, timeout: quotas._build_opener().open(req, timeout=timeout),
    )

    monitor = quotas.QuotaMonitor(clock=lambda: 10.0)
    entry = monitor.read("claude")
    assert entry["status"] == "error"
    assert entry["hint"] == "redirect"
    assert entry["windows"] == []
    assert calls == 1


def test_sentinel_token_path_and_body_never_appear_in_entry_or_caplog(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    sentinel_claude = "SENTINEL-CLAUDE-TOKEN-998877"
    sentinel_codex = "SENTINEL-CODEX-TOKEN-665544"
    sentinel_agy = "SENTINEL-AGY-RAW-OUTPUT-332211"
    sentinel_body = "SENTINEL-RAW-BODY-445566"

    claude_path = _write_claude_login(sentinel_claude)
    codex_path = _write_codex_login(sentinel_codex, "SENTINEL-ACCT-1122")

    http_scenarios: list[tuple[str, str, Any]] = [
        (
            "claude",
            "login_expired",
            lambda req, _t: (_ for _ in ()).throw(
                _make_http_error(
                    req.full_url,
                    401,
                    f"Unauthorized {sentinel_claude}",
                    f"{sentinel_body} {claude_path}".encode(),
                )
            ),
        ),
        (
            "claude",
            "error",
            lambda _req, _t: (_ for _ in ()).throw(
                URLError(f"failed with {sentinel_claude} at {claude_path}")
            ),
        ),
        (
            "claude",
            "error",
            lambda _req, _t: (_ for _ in ()).throw(
                RuntimeError(f"boom {sentinel_claude} {claude_path}")
            ),
        ),
        (
            "codex",
            "error",
            lambda _req, _t: _FakeResponse(
                f"not-json {sentinel_body} {sentinel_codex}".encode()
            ),
        ),
    ]

    agy_scenarios: list[tuple[str, Any]] = [
        (
            "unavailable",
            lambda _t=20.0: (_ for _ in ()).throw(
                subprocess.TimeoutExpired(
                    ["agy", "usage", "--json"],
                    20.0,
                    output=sentinel_agy,
                    stderr=sentinel_agy,
                )
            ),
        ),
        (
            "error",
            lambda _t=20.0: (_ for _ in ()).throw(OSError(f"spawn failed {sentinel_agy}")),
        ),
        (
            "error",
            lambda _t=20.0: (1, sentinel_agy, f"stderr {sentinel_agy}"),
        ),
        (
            "error",
            lambda _t=20.0: (0, f"not-json {sentinel_agy}", ""),
        ),
    ]

    secrets = (
        sentinel_claude,
        sentinel_codex,
        "SENTINEL-ACCT-1122",
        sentinel_agy,
        sentinel_body,
        str(claude_path),
        str(codex_path),
    )

    for idx, (provider, expected_status, opener) in enumerate(http_scenarios):
        caplog.clear()
        monkeypatch.setattr(quotas, "_open", opener)
        monitor = quotas.QuotaMonitor(clock=lambda t=float(idx): t)
        with caplog.at_level("DEBUG", logger="refract"):
            entry = monitor.read(provider)
        assert entry["status"] == expected_status
        assert len(caplog.records) == 1
        serialized = json.dumps(entry)
        log_dump = caplog.text + " ".join(
            f"{r.getMessage()} {r.__dict__}" for r in caplog.records
        )
        for secret in secrets:
            assert secret not in serialized
            assert secret not in log_dump

    for idx, (expected_status, agy_runner) in enumerate(agy_scenarios):
        caplog.clear()
        monkeypatch.setattr(quotas, "_run_agy_usage", agy_runner)
        monitor = quotas.QuotaMonitor(clock=lambda t=float(idx): t)
        with caplog.at_level("DEBUG", logger="refract"):
            entry = monitor.read("antigravity")
        assert entry["status"] == expected_status
        assert len(caplog.records) == 1
        serialized = json.dumps(entry)
        log_dump = caplog.text + " ".join(
            f"{r.getMessage()} {r.__dict__}" for r in caplog.records
        )
        for secret in secrets:
            assert secret not in serialized
            assert secret not in log_dump


def test_monitor_returns_defensive_copies_and_does_not_modify_credentials(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cred_path = _write_claude_login("immutable-token")
    before = cred_path.read_text(encoding="utf-8")

    monkeypatch.setattr(
        quotas,
        "_open",
        lambda _req, _timeout: _FakeResponse(_load_fixture_bytes("claude_usage.json")),
    )
    monitor = quotas.QuotaMonitor(clock=lambda: 10.0)
    first = monitor.read("claude")
    windows = first["windows"]
    assert isinstance(windows, list)
    windows.clear()
    first["status"] = "mutated"

    second = monitor.read("claude")
    assert second["status"] == "ok"
    assert isinstance(second["windows"], list)
    assert len(second["windows"]) == 3
    assert cred_path.read_text(encoding="utf-8") == before

    with pytest.raises(ValueError):
        monitor.read("unknown")


def test_codex_infinite_limit_window_seconds_survives_with_null_minutes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_codex_login()
    raw = (
        b'{"rate_limit": {"primary_window": {"used_percent": 25, '
        b'"limit_window_seconds": Infinity, "reset_at": 1778343402}}}'
    )
    monkeypatch.setattr(quotas, "_open", lambda _req, _timeout: _FakeResponse(raw))
    monitor = quotas.QuotaMonitor(clock=lambda: 10.0)
    entry = monitor.read("codex")
    assert entry["status"] == "ok"
    assert entry["hint"] is None
    assert entry["windows"] == [
        {
            "id": "primary",
            "label": "primary",
            "used_percent": 25.0,
            "window_minutes": None,
            "resets_at": "2026-05-09T16:16:42+00:00",
        }
    ]


def test_remote_reads_are_cached_per_provider_and_remote(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("REFRACT_QUOTA_PROBE", raising=False)
    calls: list[tuple[str, str, str, str]] = []

    async def fake_call(remote, op, control, data=b"", *, timeout_s):
        calls.append((remote.id, op, control["provider"], control["url"]))
        return {"ok": True, "status": "ok", "body": json.dumps({"five_hour": {"utilization": 42, "resets_at": None}})}

    def local_probe() -> None:
        raise AssertionError("a remote read probed the local login")

    monkeypatch.setattr(quotas, "call", fake_call)
    monkeypatch.setattr(quotas, "_probe_claude", local_probe)
    monitor = quotas.QuotaMonitor(clock=lambda: 10.0)
    homepc = RemoteHostConfig("homepc", enable_quota_probe=True)
    first = monitor.read("claude", remote=homepc)
    assert (first["status"], first["windows"][0]["used_percent"]) == ("ok", 42.0)
    assert monitor.read("claude", remote=homepc) == first
    monitor.read("claude", remote=RemoteHostConfig("other", enable_quota_probe=True))
    assert calls == [
        ("homepc", "quota", "claude", quotas._CLAUDE_USAGE_URL),
        ("other", "quota", "claude", quotas._CLAUDE_USAGE_URL),
    ]


def test_remote_read_failures_map_to_fixed_statuses(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("REFRACT_QUOTA_PROBE", raising=False)

    async def fake_call(remote, op, control, data=b"", *, timeout_s):
        if control["provider"] == "codex":
            raise RemoteError("ssh_failed", "Remote call failed")
        return {"ok": True, "status": "no_login", "hint": "Run claude once on the host"}

    monkeypatch.setattr(quotas, "call", fake_call)
    monitor = quotas.QuotaMonitor(clock=lambda: 10.0)
    homepc = RemoteHostConfig("homepc", enable_quota_probe=True)
    claude = monitor.read("claude", remote=homepc)
    assert (claude["status"], claude["hint"]) == ("no_login", "Run claude once on the host")
    codex = monitor.read("codex", remote=homepc)
    assert (codex["status"], codex["hint"]) == ("unavailable", "Remote call failed")
