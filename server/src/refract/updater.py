"""Check GitHub for the latest Refract release and print the upgrade command."""

from __future__ import annotations

import http.client
import json
import re
from collections.abc import Callable
from dataclasses import dataclass
from importlib import metadata
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

RELEASE_URL = "https://api.github.com/repos/sitien173/refract/releases/latest"
RELEASE_HOST = "api.github.com"
MAX_RELEASE_BYTES = 256 * 1024
HTTP_TIMEOUT_S = 10.0

_TAG_RE = re.compile(r"^v?[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}\Z")
_VERSION_RE = re.compile(r"^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}\Z")

UPDATE_COMMANDS: tuple[tuple[str, str], ...] = (
    ("server", 'uv tool install --force "refract @ git+https://github.com/sitien173/refract#subdirectory=server"'),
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


def run_update(*, out: Callable[[str], None] = print) -> int:
    """Check the latest release and print the upgrade command."""
    installed = _installed_version()
    result = check_release(installed)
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
