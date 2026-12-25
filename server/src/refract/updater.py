"""Check GitHub for the latest Refract release, cache the result, and move this install to the Rust server.

The Rust server replaces this Python server. `refract update` installs its binary with the install script of the release
and then removes the `uv tool` install. Another kind of install, such as a checkout, gets the commands to run.
"""

from __future__ import annotations

import http.client
import json
import math
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import tomllib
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
SCRIPTS_URL = "https://raw.githubusercontent.com/sitien173/refract"
MAX_RELEASE_BYTES = 256 * 1024
MAX_SCRIPT_BYTES = 256 * 1024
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

_WINDOWS = os.name == "nt"
_BINARY_NAME = "refract.exe" if _WINDOWS else "refract"
_SCRIPT_NAME = "install.ps1" if _WINDOWS else "install.sh"
_POWERSHELL = ("powershell", "-NoProfile", "-ExecutionPolicy", "Bypass")
_INSTALL_COMMAND = (
    f'powershell -ExecutionPolicy Bypass -c "irm {SCRIPTS_URL}/main/scripts/install.ps1 | iex"'
    if _WINDOWS
    else f"curl -fsSL {SCRIPTS_URL}/main/scripts/install.sh | sh"
)

UPDATE_COMMANDS: tuple[tuple[str, str], ...] = (
    ("server", _INSTALL_COMMAND),
    ("claude", "claude plugin marketplace update refract && claude plugin update refract@refract"),
)


class _SameHostRedirect(HTTPRedirectHandler):
    def redirect_request(self, req: Request, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> Request | None:
        parts = urlsplit(newurl)
        if parts.scheme != "https" or parts.hostname != urlsplit(req.full_url).hostname:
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


class _MoveError(Exception):
    """The Rust server is not installed. The Python server stays."""


# Windows cannot delete a program that runs, so this script waits until every process of the uv install ended. The first
# wait covers this process: its executable is the base Python, which is outside the environment.
_WINDOWS_REMOVAL = """
Wait-Process -Id $env:REFRACT_MOVE_PID -Timeout 60 -ErrorAction SilentlyContinue
$folder = $env:REFRACT_MOVE_ENVIRONMENT + '\\'
$deadline = (Get-Date).AddSeconds(60)
do {
    Start-Sleep -Milliseconds 200
    $busy = @(Get-Process -ErrorAction SilentlyContinue | Where-Object {
        $_.Path -and ($_.Path -eq $env:REFRACT_MOVE_ENTRY -or $_.Path.StartsWith($folder, 'OrdinalIgnoreCase'))
    })
} while ($busy -and (Get-Date) -lt $deadline)
if ($busy) { Write-Host ('The Python server still runs in process ' + ($busy.Id -join ', ') + '.') }
else { & $env:REFRACT_MOVE_UV tool uninstall refract }
if ($busy -or $LASTEXITCODE -ne 0) { Write-Host 'To remove the Python server, run: uv tool uninstall refract' }
"""


def _uv_receipt() -> Path | None:
    """Return the receipt that `uv tool install` writes, or None for another kind of install."""
    receipt = Path(sys.prefix) / "uv-receipt.toml"
    return receipt if receipt.is_file() else None


def _entry_point(receipt: Path) -> str:
    """Return the path of the `refract` program that uv installed, or an empty string."""
    try:
        entries = tomllib.loads(receipt.read_text(encoding="utf-8"))["tool"]["entrypoints"]
        return next(str(Path(entry["install-path"])) for entry in entries if entry["name"] == "refract")
    except (OSError, ValueError, KeyError, TypeError, StopIteration):
        return ""


def _daemon_running() -> bool:
    from refract import daemon_control

    return daemon_control.port_open(*daemon_control.configured_endpoint())


def _service_installed() -> bool:
    from refract import service

    try:
        return service.is_installed(service.build_spec())
    except (service.ServiceError, OSError):
        return False


def _child_env(**extra: str) -> dict[str, str]:
    # PowerShell 7 puts its own modules in PSModulePath, and Windows PowerShell cannot load them.
    kept = {name: value for name, value in os.environ.items() if name.upper() != "PSMODULEPATH"}
    return kept | extra


def _download_script(version: str, target: Path) -> None:
    url = f"{SCRIPTS_URL}/v{version}/scripts/{_SCRIPT_NAME}"
    try:
        with _open_release(Request(url, headers={"User-Agent": "refract-updater"}), HTTP_TIMEOUT_S) as reply:
            body = reply.read(MAX_SCRIPT_BYTES + 1)
    except (http.client.HTTPException, OSError, ValueError) as exc:
        raise _MoveError(f"cannot download {url}: {exc}") from exc
    if len(body) > MAX_SCRIPT_BYTES:
        raise _MoveError(f"{url} is too large")
    target.write_bytes(body)


def _install_binary(version: str) -> Path:
    """Run the install script of the release, then the installed binary. Return the path of the binary."""
    directory = Path(os.environ.get("REFRACT_INSTALL_DIR") or Path.home() / ".refract" / "bin").absolute()
    binary = directory / _BINARY_NAME
    try:
        with tempfile.TemporaryDirectory(prefix="refract-update-") as folder:
            script = Path(folder) / _SCRIPT_NAME
            _download_script(version, script)
            argv = [*_POWERSHELL, "-File", str(script)] if _WINDOWS else ["sh", str(script)]
            env = _child_env(REFRACT_VERSION=version, REFRACT_INSTALL_DIR=str(directory))
            if subprocess.run(argv, env=env, check=False).returncode != 0:
                raise _MoveError("the install script failed")
        reply = subprocess.run(
            [str(binary), "--version"], capture_output=True, text=True, errors="replace", timeout=60, check=False
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise _MoveError(str(exc)) from exc
    if reply.returncode != 0 or version not in reply.stdout.split():
        raise _MoveError(f"{binary} does not report version {version}")
    return binary


def _remove_uv_install(receipt: Path, out: Callable[[str], None]) -> int:
    """Remove the Python server. Call it only after the Rust binary ran."""
    uv = shutil.which("uv")
    if uv is None:
        out("uv is not on PATH. To remove the Python server, run: uv tool uninstall refract")
        return 1
    try:
        if not _WINDOWS:
            return subprocess.run([uv, "tool", "uninstall", "refract"], check=False).returncode
        subprocess.Popen(
            [*_POWERSHELL, "-Command", _WINDOWS_REMOVAL],
            stdin=subprocess.DEVNULL,
            env=_child_env(
                REFRACT_MOVE_PID=str(os.getpid()),
                REFRACT_MOVE_ENVIRONMENT=str(receipt.parent),
                REFRACT_MOVE_ENTRY=_entry_point(receipt),
                REFRACT_MOVE_UV=uv,
            ),
        )
    except OSError as exc:
        out(f"Cannot remove the Python server: {exc}. Run: uv tool uninstall refract")
        return 1
    out("uv removes the Python server after this command ends.")
    return 0


def _move_to_binary(version: str, receipt: Path, out: Callable[[str], None]) -> int:
    out(f"The Rust server replaces this Python server. Installing Refract {version}.")
    if _daemon_running():
        out("The daemon runs. Run `refract stop`, then run `refract update` again.")
        return 1
    sys.stdout.flush()
    try:
        binary = _install_binary(version)
    except _MoveError as exc:
        out(f"Update failed: {exc}. The Python server stays installed.")
        return 1
    if _service_installed():
        out("The login service still starts the Python server. Run `refract service install` in a new terminal.")
    out(f"The Rust server is at {binary}.")
    sys.stdout.flush()
    return _remove_uv_install(receipt, out)


def run_update(*, now: Callable[[], float] | None = None, out: Callable[[str], None] = print) -> int:
    """Check the latest release, update the cache, and move a `uv tool` install to the Rust server.

    Another kind of install gets the upgrade commands.
    """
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
    receipt, latest = _uv_receipt(), result.version
    moves = receipt is not None and installed is not None and latest is not None and not _is_newer(installed, latest)
    for name, command in UPDATE_COMMANDS:
        if name != "server" or not moves:
            out(f"{name}: {command}")
    if receipt is None or latest is None or not moves:
        return 0
    return _move_to_binary(latest, receipt, out)
