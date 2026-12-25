"""Binary-agnostic launcher, process helpers, and frozen constants for the black-box contract and e2e tests.

REFRACT_BIN names the server under test. When it is unset, the tests run the Python server in this checkout.
The tests that stay black-box import nothing from refract. The literals below equal the refract constants,
and a python_only test (tests/contract/test_harness.py) checks that they still do.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import sys
from typing import Any

PYTHON_LAUNCHER = "import sys; from refract.cli import main; sys.exit(main())"

MAX_RESPONSE_BYTES = 9_000
MAX_POST_BYTES = 64 * 1024
SCHEMA_VERSION = 12
JOB_STATES = ("queued", "running", "succeeded", "failed", "cancelled", "interrupted")
ERROR_CODES = (
    "unknown_project", "invalid_path", "unknown_job", "unknown_profile", "invalid_state", "config_invalid",
    "daemon_stopping", "invalid_request", "response_too_large", "internal_error", "targets_unavailable",
    "csrf_rejected", "forbidden", "unauthorized", "conflict", "invalid_args", "not_found",
    "runtime_unavailable", "shutdown_unavailable", "unsupported_media_type", "agent_unrouted",
    "checkpoint_too_large",
)

# With these variables, a daemon opens no connection outside the machine and sends no desktop notification.
# Nothing listens on port 1, so a Telegram relay cannot reach a server.
NO_NETWORK_ENV = {
    "DO_NOT_TRACK": "1",
    "REFRACT_NO_UPDATE_CHECK": "1",
    "REFRACT_QUOTA_PROBE": "0",
    "REFRACT_DESKTOP_NOTIFICATIONS": "0",
    "REFRACT_TELEGRAM_API_BASE_URL": "http://127.0.0.1:1",
}

# A console program started by a process without a console opens a visible window on Windows.
_CREATE_NO_WINDOW = 0x08000000


def refract_command() -> list[str]:
    """Return the argv prefix that runs the refract CLI under test.

    REFRACT_BIN selects another binary. On Windows the `.exe` suffix is added when it is missing.
    A REFRACT_BIN that names no file raises RuntimeError, so a daemon start fails with a clear message.
    """
    configured = os.environ.get("REFRACT_BIN")
    if not configured:
        return [sys.executable, "-c", PYTHON_LAUNCHER]
    candidate = configured
    if sys.platform == "win32" and not candidate.lower().endswith(".exe"):
        candidate += ".exe"
    resolved = shutil.which(candidate)
    if resolved is None:
        raise RuntimeError(f"REFRACT_BIN names a missing or non-executable file: {candidate!r}")
    return [resolved]


def process_group_kwargs() -> dict[str, Any]:
    """Return `Popen` options for a new, independently cancellable group that opens no window on Windows."""
    if os.name == "nt":
        return {"creationflags": getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0) | _CREATE_NO_WINDOW}
    return {"start_new_session": True}


def _taskkill(process_id: int, *, force: bool, timeout_s: float) -> None:
    taskkill = shutil.which("taskkill")
    if taskkill is None:
        return
    command = [taskkill, "/PID", str(process_id), "/T"]
    if force:
        command.append("/F")
    try:
        subprocess.run(
            command,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
            shell=False,
            timeout=max(1.0, timeout_s),
        )
    except (OSError, subprocess.SubprocessError):
        return


def kill_process_tree(pid: int) -> None:
    """Kill a POSIX process group or Windows process tree without waiting."""
    if os.name == "nt":
        _taskkill(pid, force=True, timeout_s=5)
        return
    try:
        os.killpg(pid, signal.SIGKILL)
    except OSError:
        return


__all__ = [
    "ERROR_CODES",
    "JOB_STATES",
    "MAX_POST_BYTES",
    "MAX_RESPONSE_BYTES",
    "NO_NETWORK_ENV",
    "PYTHON_LAUNCHER",
    "SCHEMA_VERSION",
    "kill_process_tree",
    "process_group_kwargs",
    "refract_command",
]
