"""Check GitHub for the latest Refract release, cache the result, and print upgrade commands."""

from __future__ import annotations

import http.client
import json
import math
import os
import re
import stat
import tempfile
import time
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass
from importlib import metadata
from pathlib import Path
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from refract.config import refract_home
from refract.installer import _file_lock, _is_link

RELEASE_URL = "https://api.github.com/repos/sitien173/refract/releases/latest"
RELEASE_HOST = "api.github.com"
MAX_RELEASE_BYTES = 256 * 1024
HTTP_TIMEOUT_S = 10.0
CHECK_TTL_S = 24 * 60 * 60
CACHE_MAX_BYTES = 64 * 1024
CACHE_NAME = "update-check.json"
NOTIFIED_NAME = "update-notified.json"

_TAG_RE = re.compile(r"^v?[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}\Z")
_VERSION_RE = re.compile(r"^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}\Z")
_DISABLED_VALUES = frozenset({"1", "true", "yes"})
_REPLACE_ATTEMPTS = 10
_REPLACE_RETRY_DELAY_S = 0.05

UPDATE_COMMANDS: tuple[tuple[str, str], ...] = (
    ("server", 'uv tool install --force "refract @ git+https://github.com/sitien173/refract#subdirectory=server"'),
    ("claude", "claude plugin marketplace update refract && claude plugin update refract@refract"),
    ("codex", "codex plugin marketplace upgrade && codex plugin add refract@refract"),
    ("agy", "agy plugin install https://github.com/sitien173/refract"),
    ("agy-ide", "refract uninstall -p agy-ide && refract install -p agy-ide"),
    ("pi", "pi update https://github.com/sitien173/refract"),
)


class _SameHostRedirect(HTTPRedirectHandler):
    def redirect_request(self, req: Request, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> Request | None:
        parts = urlsplit(newurl)
        if parts.scheme != "https" or parts.hostname != RELEASE_HOST:
            raise URLError("cross-host redirect refused")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _open_release(request: Request, timeout: float) -> Any:
    return build_opener(_SameHostRedirect()).open(request, timeout=timeout)


@dataclass(frozen=True, slots=True)
class _ReleaseResult:
    state: str
    detail: str
    version: str | None = None


def _installed_version() -> str | None:
    try:
        version = metadata.version("refract")
    except metadata.PackageNotFoundError:
        return None
    return version if _VERSION_RE.match(version) else None


def check_release(installed: str | None) -> _ReleaseResult:
    """Compare the latest stable release with ``installed``. Remote text never leaves this function."""
    failed = _ReleaseResult("failed", "cannot check")
    if installed is None or not _VERSION_RE.match(installed):
        return failed
    req = Request(RELEASE_URL, headers={"Accept": "application/vnd.github+json", "User-Agent": "refract-updater"})
    try:
        with _open_release(req, HTTP_TIMEOUT_S) as r: body = r.read(MAX_RELEASE_BYTES + 1)
    except HTTPError as exc:
        return _ReleaseResult("current", "no published release") if exc.code == 404 else failed
    except (http.client.HTTPException, URLError, OSError, ValueError):
        return failed
    if len(body) > MAX_RELEASE_BYTES: return failed
    try:
        release = json.loads(body)
    except ValueError:
        return failed
    if not isinstance(release, dict) or not isinstance(tag := release.get("tag_name"), str): return failed
    if release.get("draft") is True or release.get("prerelease") is True:
        return _ReleaseResult("current", "no stable release")
    if not _TAG_RE.match(tag): return failed
    latest = tag.removeprefix("v")
    if tuple(int(p) for p in latest.split(".")) > tuple(int(p) for p in installed.split(".")):
        return _ReleaseResult("update", f"release {latest} available", latest)
    return _ReleaseResult("current", "up to date", latest)


def _valid_version(value: object) -> str | None:
    return value if isinstance(value, str) and _VERSION_RE.match(value) else None


def _version_tuple(version: str) -> tuple[int, ...]:
    return tuple(int(part) for part in version.split("."))


def _is_newer(candidate: str, current: str) -> bool:
    return _version_tuple(candidate) > _version_tuple(current)


def _has_schema_v1(data: dict[str, Any]) -> bool:
    schema = data.get("schema")
    return isinstance(schema, int) and not isinstance(schema, bool) and schema == 1


def _is_fresh_cache(prev: dict[str, Any] | None, checked_at: float) -> bool:
    if prev is None or not _has_schema_v1(prev):
        return False
    ts = prev.get("checked_at")
    if isinstance(ts, bool) or not isinstance(ts, (int, float)):
        return False
    try:
        if not math.isfinite(ts):
            return False
        age = checked_at - ts
    except OverflowError:
        return False
    return 0 <= age < CHECK_TTL_S


def _read_json_file(path: Path) -> dict[str, Any] | None:
    """Safely read a regular JSON object file up to CACHE_MAX_BYTES, refusing links."""
    flags = (
        os.O_RDONLY
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_NONBLOCK", 0)
        | getattr(os, "O_BINARY", 0)
    )
    try:
        if _is_link(path):
            return None
        fd = os.open(path, flags)
        try:
            fd_stat = os.fstat(fd)
            if not stat.S_ISREG(fd_stat.st_mode) or not os.path.samestat(fd_stat, os.lstat(path)):
                return None
            chunks: list[bytes] = []
            total = 0
            while total <= CACHE_MAX_BYTES:
                chunk = os.read(fd, CACHE_MAX_BYTES + 1 - total)
                if not chunk:
                    break
                chunks.append(chunk)
                total += len(chunk)
        finally:
            os.close(fd)
        if total > CACHE_MAX_BYTES:
            return None
        data = json.loads(b"".join(chunks).decode("utf-8"))
    except (OSError, ValueError, RecursionError):
        return None
    return data if isinstance(data, dict) else None


def write_cache(path: Path, payload: dict[str, Any]) -> None:
    if _is_link(path):
        raise OSError(f"{path} is a link")
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}-", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle)
        if _is_link(path):
            raise OSError(f"{path} is a link")
        _replace_with_retry(tmp, path)
    except BaseException:
        with suppress(OSError):
            os.unlink(tmp)
        raise


def _replace_with_retry(tmp: str, path: Path) -> None:
    """Retry os.replace when Windows denies it while a reader holds the destination open."""
    for attempt in range(_REPLACE_ATTEMPTS):
        try:
            os.replace(tmp, path)
            return
        except PermissionError:
            if attempt == _REPLACE_ATTEMPTS - 1:
                raise
            time.sleep(_REPLACE_RETRY_DELAY_S)


def _cache_payload(checked_at: float, result: _ReleaseResult | None) -> dict[str, Any]:
    ver = _valid_version(result.version) if result else None
    return {
        "schema": 1,
        "checked_at": checked_at,
        "latest_version": ver,
        "update_available": bool(result and result.state == "update"),
    }


def _preserved_payload(
    checked_at: float,
    latest_version: str | None,
    installed: str | None,
) -> dict[str, Any]:
    ver = _valid_version(latest_version)
    update_available = bool(ver and installed and _is_newer(ver, installed))
    return {
        "schema": 1,
        "checked_at": checked_at,
        "latest_version": ver,
        "update_available": update_available,
    }


def update_check_disabled() -> bool:
    """Return True when REFRACT_NO_UPDATE_CHECK opts out of update checks."""
    return os.environ.get("REFRACT_NO_UPDATE_CHECK", "").lower() in _DISABLED_VALUES


def read_update_status(home: Path) -> str | None:
    """Return the cached version when it is valid and newer than the installed version."""
    data = _read_json_file(home / CACHE_NAME)
    if data is None or not _has_schema_v1(data):
        return None
    latest = _valid_version(data.get("latest_version"))
    installed = _installed_version()
    if latest is None or installed is None or not _is_newer(latest, installed):
        return None
    return latest


def claim_update_notification(
    home: Path,
    version: str,
    *,
    now: Callable[[], float] | None = None,
) -> bool:
    """Claim one desktop notification per version across processes."""
    valid = _valid_version(version)
    if valid is None:
        return False
    lock_path = home / "update-notified.lock"
    try:
        if _is_link(lock_path):
            return False
        with _file_lock(lock_path) as held:
            if not held:
                return False
            path = home / NOTIFIED_NAME
            stored = _read_json_file(path)
            if stored is not None and _has_schema_v1(stored):
                notified = _valid_version(stored.get("notified_version"))
                if notified is not None and not _is_newer(valid, notified):
                    return False
            write_cache(
                path,
                {
                    "schema": 1,
                    "notified_version": valid,
                    "notified_at": (now or time.time)(),
                },
            )
            return True
    except OSError:
        return False


def run_check(*, now: Callable[[], float] | None = None, home: Path | None = None) -> int:
    """Run a quiet, 24-hour-throttled update check and write the cache."""
    cache_home = refract_home() if home is None else home
    path = cache_home / CACHE_NAME
    lock_path = path.with_name("update-check.lock")
    try:
        if _is_link(lock_path):
            return 0
        with _file_lock(lock_path) as held:
            if not held:
                return 0
            checked_at = (now or time.time)()
            prev = _read_json_file(path)
            if _is_fresh_cache(prev, checked_at):
                return 0
            installed = _installed_version()
            prev_version = (
                _valid_version(prev.get("latest_version"))
                if prev is not None and _has_schema_v1(prev)
                else None
            )
            write_cache(path, _preserved_payload(checked_at, prev_version, installed))
            result = check_release(installed)
            if result.state != "failed":
                write_cache(path, _cache_payload(checked_at, result))
    except OSError:
        return 0
    return 0


def run_update(*, now: Callable[[], float] | None = None, out: Callable[[str], None] = print) -> int:
    """Check the latest release, update the cache, and print the per-component upgrade commands."""
    installed = _installed_version()
    result = check_release(installed)
    with suppress(OSError):
        write_cache(refract_home() / CACHE_NAME, _cache_payload((now or time.time)(), result))
    out(
        "Update check failed." if result.state == "failed" else (
            f"Update available: {result.version} (installed {installed})."
            if result.state == "update"
            else f"Up to date: {result.version or result.detail} (installed {installed})."
        )
    )
    for name, command in UPDATE_COMMANDS:
        out(f"{name}: {command}")
    return 0
