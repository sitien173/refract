"""Tests for provider quota probes, normalization, and caching."""

from __future__ import annotations

import http.client
import io
import json
import os
import threading
import urllib.request
import urllib.response
from importlib import metadata
from pathlib import Path
from typing import Any, Self
from urllib.error import HTTPError, URLError

import pytest

from refract import quotas

FIXTURES_DIR = Path(__file__).parent / "fixtures" / "quotas"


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


def test_conftest_clears_provider_home_env_vars() -> None:
    assert os.environ.get("CLAUDE_CONFIG_DIR") is None
    assert os.environ.get("CODEX_HOME") is None
    assert os.environ.get("REFRACT_QUOTA_PROBE") is None


@pytest.mark.parametrize(
    "filename",
    [
        "claude_usage.json",
        "codex_usage.json",
        "antigravity_summary.json",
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
    assert quotas.CACHE_TTL_S == 60.0
    assert quotas.REMOTE_TIMEOUT_S == 5.0
    assert quotas.LOOPBACK_TIMEOUT_S == 2.0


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


def test_antigravity_credentials_picks_newest_valid_ls_json_only(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert quotas._read_antigravity_credentials() is None

    daemon_dir = Path.home() / ".gemini" / "antigravity-cli" / "daemon"
    daemon_dir.mkdir(parents=True)
    # Non-file env var discovery must be ignored.
    monkeypatch.setenv("ANTIGRAVITY_LS_ADDRESS", "127.0.0.1:9999")
    monkeypatch.setenv("ANTIGRAVITY_CSRF_TOKEN", "env-csrf-ignored")
    assert quotas._read_antigravity_credentials() is None

    older = daemon_dir / "ls_older.json"
    older.write_text(
        json.dumps({"httpPort": 41001, "csrfToken": "csrf-older"}),
        encoding="utf-8",
    )
    newer = daemon_dir / "ls_newer.json"
    newer.write_text(
        json.dumps({"httpPort": 42002, "csrfToken": "csrf-newer"}),
        encoding="utf-8",
    )
    corrupt_newest = daemon_dir / "ls_corrupt.json"
    corrupt_newest.write_text("{bad json", encoding="utf-8")

    os.utime(older, (1_700_000_000, 1_700_000_000))
    os.utime(newer, (1_700_000_100, 1_700_000_100))
    os.utime(corrupt_newest, (1_700_000_200, 1_700_000_200))

    assert quotas._read_antigravity_credentials() == (42002, "csrf-newer")


def test_antigravity_credentials_requires_valid_port_and_csrf() -> None:
    daemon_dir = Path.home() / ".gemini" / "antigravity-cli" / "daemon"
    daemon_dir.mkdir(parents=True)
    (daemon_dir / "ls_no_csrf.json").write_text(
        json.dumps({"httpPort": 42002}),
        encoding="utf-8",
    )
    (daemon_dir / "ls_bool_port.json").write_text(
        json.dumps({"httpPort": True, "csrfToken": "csrf"}),
        encoding="utf-8",
    )
    assert quotas._read_antigravity_credentials() is None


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

    agy_req = quotas._build_antigravity_request(42421, "csrf-123")
    agy_headers = _headers_lower(agy_req)
    assert agy_req.full_url == (
        "http://127.0.0.1:42421/"
        "exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary"
    )
    assert agy_req.get_method() == "POST"
    assert agy_req.data == b"{}"
    assert agy_headers["x-codeium-csrf-token"] == "csrf-123"
    assert agy_headers["content-type"] == "application/json"
    assert agy_headers["user-agent"] == "refract/4.1.4"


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
    opener = quotas._build_opener(req)
    with pytest.raises(quotas._RedirectRefusedError):
        opener.open(req, timeout=1.0)
    assert calls == 1


def test_opener_uses_no_proxy_for_loopback_and_system_proxy_for_remote(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("HTTP_PROXY", "http://proxy.example:8080")
    monkeypatch.setenv("HTTPS_PROXY", "http://proxy.example:8443")

    loopback_req = urllib.request.Request("http://127.0.0.1:42421/quota")
    loopback_opener = quotas._build_opener(loopback_req)
    loopback_proxy_handlers = [
        h for h in loopback_opener.handlers if isinstance(h, urllib.request.ProxyHandler)
    ]
    assert all(handler.proxies == {} for handler in loopback_proxy_handlers)

    seen_hosts: list[str] = []

    def fake_http_open(
        _self: urllib.request.HTTPHandler, req: urllib.request.Request
    ) -> Any:
        seen_hosts.append(req.host)
        return _make_urllib_response(req.full_url, code=200, msg="OK", body=b"{}")

    monkeypatch.setattr(urllib.request.HTTPHandler, "http_open", fake_http_open)
    with loopback_opener.open(loopback_req, timeout=1.0):
        pass
    assert seen_hosts == ["127.0.0.1:42421"]

    remote_req = urllib.request.Request("https://api.anthropic.com/api/oauth/usage")
    remote_opener = quotas._build_opener(remote_req)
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


def _write_antigravity_discovery(
    port: int = 42421,
    csrf_token: str = "fake-csrf-token",
) -> Path:
    daemon_dir = Path.home() / ".gemini" / "antigravity-cli" / "daemon"
    daemon_dir.mkdir(parents=True, exist_ok=True)
    path = daemon_dir / "ls_active.json"
    path.write_text(
        json.dumps({"pid": 1234, "httpPort": port, "csrfToken": csrf_token}),
        encoding="utf-8",
    )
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


def test_probe_antigravity_parses_fixture_and_missing_remaining_fraction(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_antigravity_discovery(port=42421, csrf_token="csrf-1")
    seen: list[tuple[urllib.request.Request, float]] = []

    def fake_open(req: urllib.request.Request, timeout: float) -> _FakeResponse:
        seen.append((req, timeout))
        return _FakeResponse(_load_fixture_bytes("antigravity_summary.json"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    entry = quotas._probe_provider("antigravity")

    assert set(entry.keys()) == ENTRY_KEYS
    assert entry["id"] == "antigravity"
    assert entry["label"] == "Antigravity"
    assert entry["status"] == "ok"
    assert entry["stale"] is False
    assert entry["hint"] is None
    assert len(seen) == 1
    assert seen[0][1] == quotas.LOOPBACK_TIMEOUT_S

    windows = entry["windows"]
    assert isinstance(windows, list)
    assert len(windows) == 2
    assert windows[0] == {
        "id": "gemini-weekly",
        "label": "Weekly Limit Remaining",
        "used_percent": 15.0,
        "window_minutes": 10080,
        "resets_at": "2026-09-30T12:00:00Z",
    }
    assert windows[1] == {
        "id": "gemini-5h",
        "label": "5-Hour Limit Remaining",
        "used_percent": 50.0,
        "window_minutes": 300,
        "resets_at": "2026-09-23T16:00:00Z",
    }

    # Missing remainingFraction counts as 0 remaining -> 100% used.
    missing_rf_body = json.dumps(
        {"response": {"buckets": [{"bucketId": "gemini-pro", "window": "daily"}]}}
    ).encode("utf-8")
    monkeypatch.setattr(
        quotas, "_open", lambda _req, _timeout: _FakeResponse(missing_rf_body)
    )
    entry2 = quotas._probe_provider("antigravity")
    assert entry2["status"] == "ok"
    assert entry2["windows"] == [
        {
            "id": "gemini-pro",
            "label": "gemini-pro",
            "used_percent": 100.0,
            "window_minutes": 1440,
            "resets_at": None,
        }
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

    agy_missing = quotas._probe_provider("antigravity")
    assert agy_missing["status"] == "no_login"
    assert agy_missing["hint"] == "Run `agy` once"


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


def test_antigravity_connection_refused_maps_to_unavailable(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write_antigravity_discovery()

    def fake_open(_req: urllib.request.Request, _timeout: float) -> Any:
        raise URLError(ConnectionRefusedError(111, "Connection refused"))

    monkeypatch.setattr(quotas, "_open", fake_open)
    entry = quotas._probe_provider("antigravity")
    assert entry["status"] == "unavailable"
    assert entry["hint"] == "Start Antigravity"
    assert entry["windows"] == []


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

    now[0] = 159.9
    second = monitor.read("claude")
    assert second == first
    assert calls == 1

    now[0] = 160.0
    third = monitor.read("claude")
    assert third["status"] == "ok"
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
        now[0] = 70.0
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
    now[0] = 61.0
    mode[0] = "503"
    stale_err = monitor.read("claude")
    assert stale_err["status"] == "error"
    assert stale_err["stale"] is True
    assert stale_err["hint"] == "HTTP 503"
    assert stale_err["windows"] == good_windows
    assert stale_err["fetched_at"] == good_fetched_at

    # Expired login after success -> login_expired with stale=True and old windows.
    now[0] = 122.0
    mode[0] = "401"
    stale_expired = monitor.read("claude")
    assert stale_expired["status"] == "login_expired"
    assert stale_expired["stale"] is True
    assert stale_expired["hint"] == "Run `claude` once to refresh the login"
    assert stale_expired["windows"] == good_windows
    assert stale_expired["fetched_at"] == good_fetched_at

    # Missing login after success -> no_login with stale=True and old windows.
    now[0] = 183.0
    cred_path.unlink()
    stale_no_login = monitor.read("claude")
    assert stale_no_login["status"] == "no_login"
    assert stale_no_login["stale"] is True
    assert stale_no_login["windows"] == good_windows
    assert stale_no_login["fetched_at"] == good_fetched_at

    # Recovery -> fresh ok reading clears stale flag.
    _write_claude_login()
    now[0] = 244.0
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
        lambda req, timeout: quotas._build_opener(req).open(req, timeout=timeout),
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
    sentinel_csrf = "SENTINEL-AGY-CSRF-332211"
    sentinel_body = "SENTINEL-RAW-BODY-445566"

    claude_path = _write_claude_login(sentinel_claude)
    codex_path = _write_codex_login(sentinel_codex, "SENTINEL-ACCT-1122")
    agy_path = _write_antigravity_discovery(42421, sentinel_csrf)

    scenarios: list[tuple[str, str, Any]] = [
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
        (
            "antigravity",
            "unavailable",
            lambda _req, _t: (_ for _ in ()).throw(
                URLError(ConnectionRefusedError(111, f"refused {sentinel_csrf} {agy_path}"))
            ),
        ),
    ]

    for idx, (provider, expected_status, opener) in enumerate(scenarios):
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
        for secret in (
            sentinel_claude,
            sentinel_codex,
            "SENTINEL-ACCT-1122",
            sentinel_csrf,
            sentinel_body,
            str(claude_path),
            str(codex_path),
            str(agy_path),
        ):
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
