"""Probe provider quotas from CLI logins, local or on a remote host, and cache normalized readings."""

from __future__ import annotations

import asyncio
import http.client
import json
import math
import os
import re
import subprocess
import sys
import threading
import time
import urllib.request
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass
from datetime import UTC, datetime
from importlib import metadata
from pathlib import Path
from typing import Any
from urllib.error import HTTPError, URLError

from refract.config.models import RemoteHostConfig
from refract.logging_setup import get_logger
from refract.remote.transport import RemoteError, call
from refract.runner.agy_catalog import run_agy_command

log = get_logger("quotas")

PROVIDERS: tuple[str, ...] = ("claude", "codex", "antigravity")
CACHE_TTL_S: float = 300.0
REFRESH_MIN_INTERVAL_S: float = 10.0
REMOTE_TIMEOUT_S: float = 5.0
AGY_USAGE_TIMEOUT_S: float = 20.0
# The host fetches with REMOTE_TIMEOUT_S or runs agy with AGY_USAGE_TIMEOUT_S; ssh adds its own start time.
REMOTE_QUOTA_TIMEOUT_S: float = 40.0
MAX_RESPONSE_BYTES: int = 256 * 1024

_DISABLED_HINT = "Quota probes are off"
_LOGGED_FAILURE_STATUSES = frozenset({"login_expired", "unavailable", "error"})
_CLAUDE_USAGE_URL = "https://api.anthropic.com/api/oauth/usage"
_CODEX_USAGE_URL = "https://chatgpt.com/backend-api/wham/usage"
_EPOCH_RESET_SENTINEL = datetime(1970, 1, 1, 0, 0, 1, tzinfo=UTC)
_NOT_LOGGED_IN_MARKER = "not logged in"

_CLAUDE_BUCKET_LABELS: dict[str, str] = {
    "five_hour": "5h",
    "seven_day": "weekly",
}
_CLAUDE_BUCKET_MINUTES: dict[str, int] = {
    "five_hour": 300,
    "seven_day": 10080,
}
_CODEX_WINDOW_NAMES: tuple[str, ...] = ("primary", "secondary")
_MINUTES_LABELS: dict[int, str] = {
    300: "5h",
    1440: "daily",
    10080: "weekly",
}
_HOURS_RE = re.compile(r"^(\d+)\s*h$")
_MINUTES_RE = re.compile(r"^(\d+)\s*m$")


@dataclass(slots=True, frozen=True)
class _ProviderSpec:
    id: str
    label: str
    cli: str


_PROVIDER_SPECS: dict[str, _ProviderSpec] = {
    "claude": _ProviderSpec("claude", "Claude", "claude"),
    "codex": _ProviderSpec("codex", "Codex", "codex"),
    "antigravity": _ProviderSpec("antigravity", "Antigravity", "agy"),
}


@dataclass(slots=True, frozen=True)
class _QuotaWindow:
    id: str
    label: str
    used_percent: float
    window_minutes: int | None
    resets_at: str | None

    def to_dict(self) -> dict[str, object]:
        return {
            "id": self.id,
            "label": self.label,
            "used_percent": self.used_percent,
            "window_minutes": self.window_minutes,
            "resets_at": self.resets_at,
        }


@dataclass(slots=True, frozen=True)
class _QuotaEntry:
    id: str
    label: str
    status: str
    stale: bool
    fetched_at: str | None
    hint: str | None
    windows: tuple[_QuotaWindow, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "id": self.id,
            "label": self.label,
            "status": self.status,
            "stale": self.stale,
            "fetched_at": self.fetched_at,
            "hint": self.hint,
            "windows": [window.to_dict() for window in self.windows],
        }


class _RedirectRefusedError(URLError):
    """Raised when an HTTP probe response attempts a redirect."""

    def __init__(self, code: int) -> None:
        super().__init__(f"redirect refused ({code})")
        self.code = code


class _ProbeFailure(Exception):
    """Internal failure with a safe, fixed status and hint."""

    def __init__(self, status: str, hint: str) -> None:
        super().__init__(status)
        self.status = status
        self.hint = hint


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Refuse every redirect so bearer and CSRF tokens are never forwarded elsewhere."""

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


def probing_enabled() -> bool:
    """Return False when ``REFRACT_QUOTA_PROBE=0``, otherwise True."""
    return os.environ.get("REFRACT_QUOTA_PROBE", "").strip() != "0"


def _user_agent() -> str:
    """Return ``refract/<version>``, falling back to ``refract/unknown`` on lookup failure."""
    try:
        version = metadata.version("refract").strip()
    except Exception:  # noqa: BLE001 - fall back to unknown if package metadata is unavailable
        version = ""
    return f"refract/{version or 'unknown'}"


def _utc_now_iso() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds")


def _clamp_percent(value: float) -> float:
    return max(0.0, min(100.0, value))


def _read_json_dict(path: Path) -> dict[str, Any] | None:
    if not path.is_file():
        return None
    try:
        parsed = json.loads(path.read_text(encoding="utf-8", errors="replace"))
    except (OSError, ValueError):
        return None
    return parsed if isinstance(parsed, dict) else None


def _non_empty_str(value: object) -> str | None:
    return value.strip() if isinstance(value, str) and value.strip() else None


def _finite_float(value: object) -> float | None:
    if value is None or isinstance(value, bool):
        return None
    if not isinstance(value, (int, float, str)):
        return None
    try:
        parsed = float(value)
    except (TypeError, ValueError):
        return None
    return parsed if math.isfinite(parsed) else None


def _epoch_to_iso(value: object) -> str | None:
    """Convert a Unix epoch integer in seconds to an ISO 8601 UTC string."""
    if value is None or isinstance(value, bool):
        return None
    if not isinstance(value, (int, float, str)):
        return None
    try:
        return datetime.fromtimestamp(int(value), tz=UTC).isoformat()
    except (TypeError, ValueError, OSError, OverflowError):
        return None


def _window_to_minutes(window: str | None) -> int | None:
    """Convert an Antigravity quota window label such as ``5h`` or ``weekly`` to minutes."""
    if not window:
        return None
    normalized = window.strip().lower()
    if normalized == "weekly":
        return 7 * 24 * 60
    if normalized == "daily":
        return 24 * 60
    if normalized == "monthly":
        return 30 * 24 * 60
    if match := _HOURS_RE.match(normalized):
        return int(match.group(1)) * 60
    if match := _MINUTES_RE.match(normalized):
        return int(match.group(1))
    return None


def _claude_home() -> Path:
    override = os.environ.get("CLAUDE_CONFIG_DIR", "").strip()
    return Path(override).expanduser() if override else Path.home() / ".claude"


def _codex_home() -> Path:
    override = os.environ.get("CODEX_HOME", "").strip()
    return Path(override).expanduser() if override else Path.home() / ".codex"


def _read_claude_credentials() -> str | None:
    """Read Claude Code's OAuth access token from ``.credentials.json``."""
    data = _read_json_dict(_claude_home() / ".credentials.json")
    if data is None:
        return None
    login = data.get("claudeAiOauth")
    if not isinstance(login, dict):
        return None
    return _non_empty_str(login.get("accessToken"))


def _read_codex_credentials() -> tuple[str, str | None] | None:
    """Read Codex's access token and optional account ID from ``auth.json``."""
    data = _read_json_dict(_codex_home() / "auth.json")
    if data is None:
        return None
    tokens = data.get("tokens")
    if not isinstance(tokens, dict):
        return None
    access_token = _non_empty_str(tokens.get("access_token"))
    if access_token is None:
        return None
    return access_token, _non_empty_str(tokens.get("account_id"))


def _build_claude_request(token: str) -> urllib.request.Request:
    return urllib.request.Request(
        _CLAUDE_USAGE_URL,
        method="GET",
        headers={
            "Accept": "application/json",
            "Authorization": f"Bearer {token}",
            "anthropic-beta": "oauth-2025-04-20",
            "User-Agent": _user_agent(),
        },
    )


def _build_codex_request(
    access_token: str,
    account_id: str | None,
) -> urllib.request.Request:
    headers: dict[str, str] = {
        "Accept": "*/*",
        "Authorization": f"Bearer {access_token}",
        "User-Agent": _user_agent(),
    }
    if account_id is not None:
        headers["ChatGPT-Account-Id"] = account_id
    return urllib.request.Request(
        _CODEX_USAGE_URL,
        method="GET",
        headers=headers,
    )


def _build_opener() -> urllib.request.OpenerDirector:
    return urllib.request.build_opener(_NoRedirect())


def _open(request: urllib.request.Request, timeout: float) -> Any:
    """Open a quota probe request with redirects refused."""
    return _build_opener().open(request, timeout=timeout)


def _run_agy_usage(timeout_s: float = AGY_USAGE_TIMEOUT_S) -> tuple[int, str, str] | None:
    """Run ``agy usage --json`` and return ``(code, stdout, stderr)``, or ``None`` if absent."""
    return run_agy_command(("usage", "--json"), timeout_s=timeout_s)


def _no_login_hint(provider: str) -> str:
    cli = _PROVIDER_SPECS[provider].cli
    if provider == "claude" and sys.platform == "darwin":
        return "Run `claude` once; on macOS, the login can be in the Keychain"
    return f"Run `{cli}` once"


def _login_expired_hint(provider: str) -> str:
    cli = _PROVIDER_SPECS[provider].cli
    return f"Run `{cli}` once to refresh the login"


def _make_entry(
    provider: str,
    *,
    status: str,
    hint: str | None,
    fetched_at: str | None = None,
    stale: bool = False,
    windows: tuple[_QuotaWindow, ...] = (),
) -> _QuotaEntry:
    spec = _PROVIDER_SPECS[provider]
    return _QuotaEntry(
        id=spec.id,
        label=spec.label,
        status=status,
        stale=stale,
        fetched_at=fetched_at,
        hint=hint,
        windows=windows,
    )


def _fetch_json(
    request: urllib.request.Request,
    *,
    timeout: float,
    provider: str,
) -> dict[str, Any]:
    try:
        with _open(request, timeout) as response:
            body = response.read(MAX_RESPONSE_BYTES + 1)
    except HTTPError as exc:
        code = int(exc.code)
        with suppress(OSError, ValueError):
            exc.close()
        if code == 401:
            raise _ProbeFailure("login_expired", _login_expired_hint(provider)) from None
        if 300 <= code < 400:
            raise _ProbeFailure("error", "redirect") from None
        raise _ProbeFailure("error", f"HTTP {code}") from None
    except _RedirectRefusedError:
        raise _ProbeFailure("error", "redirect") from None
    except TimeoutError:
        raise _ProbeFailure("error", "timeout") from None
    except URLError as exc:
        if isinstance(exc.reason, TimeoutError):
            raise _ProbeFailure("error", "timeout") from None
        raise _ProbeFailure("error", "network error") from None
    except (http.client.HTTPException, OSError):
        raise _ProbeFailure("error", "network error") from None

    if not isinstance(body, (bytes, bytearray)):
        raise _ProbeFailure("error", "invalid response")
    if len(body) > MAX_RESPONSE_BYTES:
        raise _ProbeFailure("error", "response too large")
    try:
        parsed = json.loads(bytes(body).decode("utf-8", errors="replace"))
    except ValueError:
        raise _ProbeFailure("error", "invalid response") from None
    if not isinstance(parsed, dict):
        raise _ProbeFailure("error", "invalid response")
    return parsed


def _parse_claude_usage(data: object) -> tuple[_QuotaWindow, ...]:
    if not isinstance(data, dict):
        raise _ProbeFailure("error", "invalid response")
    windows: list[_QuotaWindow] = []
    for bucket_key, value in data.items():
        if not isinstance(bucket_key, str) or not isinstance(value, dict):
            continue
        used_pct = _finite_float(value.get("utilization"))
        if used_pct is None:
            continue
        windows.append(
            _QuotaWindow(
                id=bucket_key,
                label=_CLAUDE_BUCKET_LABELS.get(bucket_key, bucket_key),
                used_percent=_clamp_percent(used_pct),
                window_minutes=_CLAUDE_BUCKET_MINUTES.get(bucket_key),
                resets_at=_non_empty_str(value.get("resets_at")),
            )
        )
    return tuple(windows)


def _parse_codex_usage(data: object) -> tuple[_QuotaWindow, ...]:
    if not isinstance(data, dict):
        raise _ProbeFailure("error", "invalid response")
    rate_limit = data.get("rate_limit")
    if not isinstance(rate_limit, dict):
        raise _ProbeFailure("error", "invalid response")
    windows: list[_QuotaWindow] = []
    for window_name in _CODEX_WINDOW_NAMES:
        window = rate_limit.get(f"{window_name}_window")
        if not isinstance(window, dict):
            continue
        used_pct = _finite_float(window.get("used_percent"))
        if used_pct is None:
            continue
        limit_secs = window.get("limit_window_seconds")
        window_minutes: int | None = None
        if limit_secs is not None and not isinstance(limit_secs, bool):
            try:
                secs = int(limit_secs)
            except (TypeError, ValueError, OverflowError):
                secs = 0
            if secs > 0:
                window_minutes = secs // 60
        label = _MINUTES_LABELS.get(window_minutes, window_name) if window_minutes else window_name
        windows.append(
            _QuotaWindow(
                id=window_name,
                label=label,
                used_percent=_clamp_percent(used_pct),
                window_minutes=window_minutes,
                resets_at=_epoch_to_iso(window.get("reset_at")),
            )
        )
    return tuple(windows)


def _parse_antigravity_reset_time(value: object) -> str | None:
    text = _non_empty_str(value)
    if text is None:
        return None
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=UTC)
    if parsed <= _EPOCH_RESET_SENTINEL:
        return None
    return text


def _parse_antigravity_usage(data: object) -> tuple[_QuotaWindow, ...]:
    if not isinstance(data, dict) or data.get("status") != "SUCCESS":
        raise _ProbeFailure("error", "invalid response")
    command = data.get("command")
    if not isinstance(command, dict):
        raise _ProbeFailure("error", "invalid response")
    command_data = command.get("data")
    if not isinstance(command_data, dict):
        raise _ProbeFailure("error", "invalid response")
    groups = command_data.get("groups")
    if not isinstance(groups, list):
        raise _ProbeFailure("error", "invalid response")
    windows: list[_QuotaWindow] = []
    for group in groups:
        if not isinstance(group, dict):
            continue
        group_name = _non_empty_str(group.get("name"))
        buckets = group.get("buckets")
        if not isinstance(buckets, list):
            continue
        for bucket in buckets:
            if not isinstance(bucket, dict):
                continue
            bucket_id = _non_empty_str(bucket.get("id"))
            if bucket_id is None:
                continue
            remaining = _finite_float(bucket.get("remaining_fraction"))
            remaining_fraction = 0.0 if remaining is None else remaining
            window_str = _non_empty_str(bucket.get("window"))
            if group_name and window_str:
                label = f"{group_name} {window_str}"
            elif group_name:
                label = group_name
            else:
                label = bucket_id
            windows.append(
                _QuotaWindow(
                    id=bucket_id,
                    label=label,
                    used_percent=_clamp_percent(round((1.0 - remaining_fraction) * 100.0, 4)),
                    window_minutes=_window_to_minutes(window_str),
                    resets_at=_parse_antigravity_reset_time(bucket.get("reset_time")),
                )
            )
    return tuple(windows)


def _probe_claude() -> tuple[_QuotaWindow, ...]:
    token = _read_claude_credentials()
    if token is None:
        raise _ProbeFailure("no_login", _no_login_hint("claude"))
    payload = _fetch_json(
        _build_claude_request(token),
        timeout=REMOTE_TIMEOUT_S,
        provider="claude",
    )
    return _parse_claude_usage(payload)


def _probe_codex() -> tuple[_QuotaWindow, ...]:
    creds = _read_codex_credentials()
    if creds is None:
        raise _ProbeFailure("no_login", _no_login_hint("codex"))
    access_token, account_id = creds
    payload = _fetch_json(
        _build_codex_request(access_token, account_id),
        timeout=REMOTE_TIMEOUT_S,
        provider="codex",
    )
    return _parse_codex_usage(payload)


def _has_not_logged_in(stdout: str, stderr: str) -> bool:
    return _NOT_LOGGED_IN_MARKER in stdout.lower() or _NOT_LOGGED_IN_MARKER in stderr.lower()


def _probe_antigravity() -> tuple[_QuotaWindow, ...]:
    try:
        result = _run_agy_usage(AGY_USAGE_TIMEOUT_S)
    except subprocess.TimeoutExpired:
        raise _ProbeFailure("unavailable", "agy usage timed out") from None
    except OSError:
        raise _ProbeFailure("error", "failed to run agy") from None
    if result is None:
        raise _ProbeFailure("no_login", _no_login_hint("antigravity"))
    returncode, stdout, stderr = result
    if returncode != 0:
        if _has_not_logged_in(stdout, stderr):
            raise _ProbeFailure("no_login", _no_login_hint("antigravity"))
        raise _ProbeFailure("error", "agy usage failed")
    try:
        payload = json.loads(stdout)
    except ValueError:
        if _has_not_logged_in(stdout, stderr):
            raise _ProbeFailure("no_login", _no_login_hint("antigravity"))
        raise _ProbeFailure("error", "invalid response") from None
    if not isinstance(payload, dict) or payload.get("status") != "SUCCESS":
        if _has_not_logged_in(stdout, stderr):
            raise _ProbeFailure("no_login", _no_login_hint("antigravity"))
        raise _ProbeFailure("error", "invalid response")
    return _parse_antigravity_usage(payload)


_REMOTE_STATUSES = frozenset({"no_login", "login_expired", "unavailable"})


def _probe_remote(provider: str, remote: RemoteHostConfig) -> tuple[_QuotaWindow, ...]:
    """Ask the host for the raw usage from its own login; the credentials stay on the host."""
    url = {"claude": _CLAUDE_USAGE_URL, "codex": _CODEX_USAGE_URL}.get(provider, "")
    control: dict[str, object] = {"provider": provider, "url": url, "user_agent": _user_agent()}
    try:
        reply = asyncio.run(call(remote, "quota", control, timeout_s=REMOTE_QUOTA_TIMEOUT_S))
    except RemoteError as exc:
        raise _ProbeFailure("unavailable", str(exc)) from None
    status = reply.get("status")
    if status != "ok":
        hint = _non_empty_str(reply.get("hint")) or "probe failed"
        raise _ProbeFailure(status if isinstance(status, str) and status in _REMOTE_STATUSES else "error", hint)
    body = reply.get("body")
    if not isinstance(body, str) or len(body) > MAX_RESPONSE_BYTES:
        raise _ProbeFailure("error", "invalid response")
    try:
        payload = json.loads(body)
    except ValueError:
        raise _ProbeFailure("error", "invalid response") from None
    parse = {"claude": _parse_claude_usage, "codex": _parse_codex_usage}.get(provider, _parse_antigravity_usage)
    return parse(payload)


def _probe_entry(provider: str, remote: RemoteHostConfig | None = None) -> _QuotaEntry:
    if provider not in _PROVIDER_SPECS:
        raise ValueError(f"Unknown quota provider: {provider!r}")
    if not probing_enabled():
        return _make_entry(provider, status="disabled", hint=_DISABLED_HINT)
    try:
        if remote is not None:
            windows = _probe_remote(provider, remote)
        elif provider == "claude":
            windows = _probe_claude()
        elif provider == "codex":
            windows = _probe_codex()
        else:
            windows = _probe_antigravity()
    except _ProbeFailure as exc:
        return _make_entry(provider, status=exc.status, hint=exc.hint)
    except Exception:  # noqa: BLE001 - boundary converts unexpected probe exceptions to fixed error
        return _make_entry(provider, status="error", hint="probe failed")
    return _make_entry(
        provider,
        status="ok",
        hint=None,
        fetched_at=_utc_now_iso(),
        windows=windows,
    )


def _probe_provider(provider: str) -> dict[str, object]:
    return _probe_entry(provider).to_dict()


@dataclass(slots=True)
class _CacheSlot:
    entry: _QuotaEntry | None = None
    cached_at: float = 0.0
    last_good_windows: tuple[_QuotaWindow, ...] | None = None
    last_good_fetched_at: str | None = None


class QuotaMonitor:
    """In-memory quota monitor, cached per provider and remote, with single-flight probing."""

    def __init__(
        self,
        clock: Callable[[], float] = time.monotonic,
        *,
        ttl_s: float = CACHE_TTL_S,
        refresh_min_interval_s: float = REFRESH_MIN_INTERVAL_S,
    ) -> None:
        self._clock = clock
        # Public so a config reload can change it; the dashboard polls at this interval.
        self.ttl_s = ttl_s
        self._refresh_min_interval_s = refresh_min_interval_s
        self._guard = threading.Lock()
        # Keyed by provider and remote id; an empty id is the local login.
        self._locks: dict[tuple[str, str], threading.Lock] = {}
        self._slots: dict[tuple[str, str], _CacheSlot] = {}

    def probing_enabled(self) -> bool:
        """Return False when ``REFRACT_QUOTA_PROBE=0``, otherwise True."""
        return probing_enabled()

    def read(
        self, provider: str, *, force: bool = False, remote: RemoteHostConfig | None = None,
    ) -> dict[str, object]:
        """Return the normalized quota entry for ``provider`` on ``remote``, probing at most once per window."""
        if provider not in _PROVIDER_SPECS:
            raise ValueError(f"Unknown quota provider: {provider!r}")
        if not self.probing_enabled():
            return _make_entry(provider, status="disabled", hint=_DISABLED_HINT).to_dict()

        key = (provider, remote.id if remote else "")
        with self._guard:
            lock = self._locks.setdefault(key, threading.Lock())
            slot = self._slots.setdefault(key, _CacheSlot())
        with lock:
            now = self._clock()
            cache_window = (
                min(self.ttl_s, self._refresh_min_interval_s) if force else self.ttl_s
            )
            if slot.entry is not None and (now - slot.cached_at) < cache_window:
                return slot.entry.to_dict()

            entry = _probe_entry(provider, remote)
            if entry.status == "disabled":
                return entry.to_dict()
            if entry.status == "ok":
                if entry.windows:
                    slot.last_good_windows = entry.windows
                    slot.last_good_fetched_at = entry.fetched_at
            else:
                if slot.last_good_windows is not None:
                    entry = _QuotaEntry(
                        id=entry.id,
                        label=entry.label,
                        status=entry.status,
                        stale=True,
                        fetched_at=slot.last_good_fetched_at,
                        hint=entry.hint,
                        windows=slot.last_good_windows,
                    )
                if entry.status in _LOGGED_FAILURE_STATUSES:
                    log.warning(
                        "Quota probe failed for %s (%s)",
                        provider,
                        entry.status,
                        extra={
                            "event": "quotas.probe_failed",
                            "provider": provider,
                            "remote": key[1],
                            "status": entry.status,
                        },
                    )
            slot.entry = entry
            slot.cached_at = self._clock()
            return entry.to_dict()


__all__ = [
    "AGY_USAGE_TIMEOUT_S",
    "CACHE_TTL_S",
    "MAX_RESPONSE_BYTES",
    "PROVIDERS",
    "REFRESH_MIN_INTERVAL_S",
    "REMOTE_QUOTA_TIMEOUT_S",
    "REMOTE_TIMEOUT_S",
    "QuotaMonitor",
    "probing_enabled",
]
