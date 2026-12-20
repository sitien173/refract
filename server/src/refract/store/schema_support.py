"""Helpers shared by the schema module and its migrations: the UTC clock and exclusive-create database backups."""

from __future__ import annotations

import os
import shutil
from datetime import UTC, datetime
from pathlib import Path

SIDECARS = ("", "-wal", "-shm")


def utc_now() -> str:
    return datetime.now(UTC).isoformat()


def backup_files(path: Path, version: int) -> tuple[str, list[str]]:
    """Copy the database and its -wal and -shm to `<name>.<version>.bak*` using exclusive create.

    Every name in SIDECARS is claimed for the backup with mode "xb", an empty file standing in for an absent source
    sidecar. Any existing entry, even a dangling symlink, fails with FileExistsError; the copies this attempt made are
    removed and the whole set retries under the next counter. No existing file is overwritten.
    """
    present = [suffix for suffix in SIDECARS if os.path.lexists(f"{path}{suffix}")]
    counter = 0
    while True:
        backup = f"{path}.{version}.bak" + (f".{counter}" if counter else "")
        counter += 1
        created: list[str] = []
        try:
            for suffix in SIDECARS:
                _copy_exclusive(f"{path}{suffix}" if suffix in present else None, f"{backup}{suffix}", created)
        except BaseException as exc:
            for name in created:
                os.unlink(name)
            if isinstance(exc, FileExistsError):
                continue
            raise
        break
    _fsync_directory(path.parent)
    return backup, present


def _fsync_directory(directory: Path) -> None:
    if os.name == "nt":  # Windows cannot open a directory for fsync; NTFS journals metadata.
        return
    fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _copy_exclusive(src: str | None, dst: str, created: list[str]) -> None:
    if os.path.lexists(dst):  # On Windows, "xb" follows a dangling symlink and creates its target.
        raise FileExistsError(dst)
    with open(dst, "xb") as out:
        created.append(dst)
        if src is not None:
            with open(src, "rb") as source:
                shutil.copyfileobj(source, out)
        out.flush()
        os.fsync(out.fileno())
