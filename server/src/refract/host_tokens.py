"""Token files of host jobs: `<home>/host-tokens/<job-id>`, readable by the owner only on POSIX."""

from __future__ import annotations

import os
import re
from pathlib import Path

DIRECTORY = "host-tokens"
_JOB_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\Z")


def token_path(home: Path, job_id: str) -> Path:
    """The token file of `job_id`; a job ID with a path separator or a dot start raises `ValueError`."""
    if _JOB_ID.fullmatch(job_id) is None:
        raise ValueError("job_id is not a valid job ID")
    return home / DIRECTORY / job_id


def write_token(home: Path, job_id: str, token: str) -> Path:
    """Write `token` to the job's file with mode 0600 in a directory with mode 0700; modes apply on POSIX only."""
    path = token_path(home, job_id)
    directory = path.parent
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    if os.name == "posix":
        directory.chmod(0o700)
    temporary = directory / f".{job_id}.tmp"
    try:
        descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_BINARY", 0), 0o600)
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(token.encode("utf-8"))
        if os.name == "posix":
            temporary.chmod(0o600)
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    return path


def read_token(home: Path, job_id: str) -> str:
    return token_path(home, job_id).read_text(encoding="utf-8").strip()


def remove_token(home: Path, job_id: str) -> None:
    token_path(home, job_id).unlink(missing_ok=True)


def purge_tokens(home: Path) -> int:
    """Delete every token file; return how many were deleted. A missing directory holds none."""
    directory = home / DIRECTORY
    if not directory.is_dir():
        return 0
    removed = 0
    for entry in directory.iterdir():
        if entry.is_file() or entry.is_symlink():
            entry.unlink(missing_ok=True)
            removed += 1
    return removed
