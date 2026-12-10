"""The progress-steps instruction for one attempt and the run folder that carries it."""

from __future__ import annotations

import hashlib
import shutil
from pathlib import Path

STEPS_INSTRUCTION = (
    "## Progress steps\n"
    "\n"
    'Report live step progress by piping `{"steps":[{"title":"...","status":"..."}]}` as UTF-8 JSON '
    "to `refract update-steps`.\n"
    "Run it as a shell command. Do not call a built-in step, plan, or task tool, "
    "because it does not report to Refract.\n"
    "Send the full ordered list of 1 to 12 short step titles at the start, on each step change, "
    "and with all steps `done` before the final reply.\n"
    "Valid statuses are `pending`, `in_progress`, `done`, `skipped`, and `failed`.\n"
    "A failed call never stops the work.\n"
    "Keep the ask URL and token values out of all output."
)


_AGY_SESSIONS = "agy-sessions"


def agy_session_dir(home: Path, project_id: str, session: str, agent: str, target_key: str) -> Path:
    """Return the run folder that one agy worker session keeps across jobs.

    Agy stores the first `--add-dir` of a conversation as its default command folder and keeps it on resume,
    so this folder must outlive the attempt.
    """
    key = f"{project_id}\x00{session}\x00{agent}\x00{target_key}"
    return home / _AGY_SESSIONS / hashlib.sha256(key.encode("utf-8")).hexdigest()[:32]


def remove_run_dir(run_dir: Path) -> None:
    """Delete one attempt's run folder, then its job folder when empty. A file held open on Windows stays.

    An agy session folder stays for the next job of the session.
    """
    if run_dir.parent.name == _AGY_SESSIONS:
        return
    shutil.rmtree(run_dir, ignore_errors=True)
    try:
        run_dir.parent.rmdir()
    except OSError:
        pass
