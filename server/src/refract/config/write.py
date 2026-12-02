"""Validate candidate config bytes and commit them to disk safely.

This module uses the standard library only, so core imports never load an
optional dependency. The TUI is the only caller that writes config files.
"""

from __future__ import annotations

import os
import stat
import tempfile
import time
from collections.abc import Callable, Iterable, Iterator
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path

from refract.config.inspection import ConfigIssue, ConfigurationLoadError, make_issue, sha256_bytes
from refract.config.load import load_config, load_config_bytes, load_project_config
from refract.config.models import CONFIG_FILE, REFRACT_DIR, DaemonConfig

LOCK_TIMEOUT_S = 2.0
LOCK_POLL_S = 0.05
REPLACE_ATTEMPTS = 5
REPLACE_DELAY_S = 0.1
NEW_FILE_MODE = 0o600
BACKUP_MODE = 0o600

Validator = Callable[[bytes], list[ConfigIssue]]


class CommitError(Exception):
    """A refused or failed commit. The file on disk keeps its previous bytes."""

    def __init__(self, code: str, message: str, issues: tuple[ConfigIssue, ...] = ()) -> None:
        super().__init__(message)
        self.code = code
        self.issues = issues


def project_config_path(root: Path) -> Path:
    return root / REFRACT_DIR / CONFIG_FILE


def revision(path: Path) -> str | None:
    """The SHA-256 of the file bytes, or None when the file does not exist."""
    try:
        return sha256_bytes(path.read_bytes())
    except FileNotFoundError:
        return None


def validate_global(data: bytes, path: Path, project_roots: Iterable[Path]) -> list[ConfigIssue]:
    """Validate global bytes, then each known project file against them."""
    try:
        base = load_config_bytes(data, path)
    except ConfigurationLoadError as exc:
        return list(exc.issues)
    issues = _profile_issues(base, None)
    for root in project_roots:
        project_path = project_config_path(root)
        if not project_path.is_file() or project_path.resolve() == path.resolve():
            continue
        try:
            merged = load_project_config(root, base, None)
            issues += [_project_issue(root, issue) for issue in _profile_issues(merged, base)]
        except ConfigurationLoadError as exc:
            issues += [_project_issue(root, issue) for issue in exc.issues]
        except OSError:
            issues.append(_project_issue(root, make_issue("unreadable_file", scope="project")))
    return issues


def _profile_issues(config: DaemonConfig, base: DaemonConfig | None) -> list[ConfigIssue]:
    """Each profile issue of the config that the base config does not already have, once."""
    known = set(base.profile_issues.values()) if base else set()
    return [issue for issue in dict.fromkeys(config.profile_issues.values()) if issue not in known]


def _project_issue(root: Path, issue: ConfigIssue) -> ConfigIssue:
    """Prefix the loc and message so the issue names the project file it came from."""
    where = root.as_posix()
    return replace(issue, loc=("project", where, *issue.loc), msg=f"Project {where}: {issue.msg}")


def validate_project(root: Path, data: bytes) -> list[ConfigIssue]:
    """Validate candidate project bytes against the global config on disk."""
    try:
        base = load_config()
        return _profile_issues(load_project_config(root, base, data), base)
    except ConfigurationLoadError as exc:
        return list(exc.issues)


def commit_global(
    path: Path, data: bytes, expected_revision: str, project_roots: Iterable[Path]
) -> None:
    roots = tuple(project_roots)
    commit(
        path, data, expected_revision, lambda candidate: validate_global(candidate, path, roots)
    )


def commit_project(root: Path, data: bytes, expected_revision: str | None) -> None:
    """Commit a project file. With no expected revision, create it and refuse an existing file."""
    commit(
        project_config_path(root),
        data,
        expected_revision,
        lambda candidate: validate_project(root, candidate),
    )


def commit(path: Path, data: bytes, expected_revision: str | None, validate: Validator) -> None:
    """Lock, check the revision, validate, back up, and replace the file.

    ``expected_revision=None`` means the file must not exist yet. Then it is created with
    create-new.
    """
    target = path.resolve()
    if expected_revision is None:
        target.parent.mkdir(parents=True, exist_ok=True)
    with _locked(target):
        current = revision(target)
        if current != expected_revision:
            raise CommitError(
                "revision_conflict", "The config file changed on disk since it was loaded."
            )
        issues = validate(data)
        if issues:
            raise CommitError("invalid", "The config is not valid.", tuple(issues))
        if expected_revision is None:
            _create_new(target, data)
            return
        mode = stat.S_IMODE(target.stat().st_mode)
        _write_backup(target)
        _replace(target, data, mode)


def _create_new(target: Path, data: bytes) -> None:
    try:
        fd = os.open(
            target,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0),
            NEW_FILE_MODE,
        )
    except FileExistsError as exc:
        raise CommitError(
            "revision_conflict", "The config file was created by another writer."
        ) from exc
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
    except OSError as exc:
        target.unlink(missing_ok=True)
        raise CommitError("write_failed", "Unable to write the config file.") from exc
    _fsync_directory(target.parent)


def _write_backup(target: Path) -> None:
    backup = target.with_name(target.name + ".bak")
    try:
        fd = os.open(
            backup, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_BINARY", 0), BACKUP_MODE
        )
        with os.fdopen(fd, "wb") as handle:
            handle.write(target.read_bytes())
        os.chmod(backup, BACKUP_MODE)
    except OSError as exc:
        raise CommitError("write_failed", "Unable to write the config backup.") from exc


def _replace(target: Path, data: bytes, mode: int) -> None:
    fd, temp_name = tempfile.mkstemp(dir=target.parent, prefix=f".{target.name}.", suffix=".tmp")
    temp = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temp, mode)
        _replace_with_retry(temp, target)
    except OSError as exc:
        temp.unlink(missing_ok=True)
        raise CommitError("write_failed", "Unable to replace the config file.") from exc
    _fsync_directory(target.parent)


def _replace_with_retry(source: Path, target: Path) -> None:
    """Windows refuses the replace while another process holds the file open; retry briefly."""
    for attempt in range(REPLACE_ATTEMPTS):
        try:
            os.replace(source, target)
            return
        except PermissionError:
            if attempt == REPLACE_ATTEMPTS - 1:
                raise
            time.sleep(REPLACE_DELAY_S)


def _fsync_directory(directory: Path) -> None:
    if os.name == "nt":
        return
    fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


@contextmanager
def _locked(target: Path) -> Iterator[None]:
    """Hold an exclusive lock on a sibling lock file for the whole read, validate, and replace."""
    lock_path = target.with_name(target.name + ".lock")
    fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        deadline = time.monotonic() + LOCK_TIMEOUT_S
        while not _try_lock(fd):
            if time.monotonic() >= deadline:
                raise CommitError("locked", "Another writer holds the config lock.")
            time.sleep(LOCK_POLL_S)
        try:
            yield
        finally:
            _unlock(fd)
    finally:
        os.close(fd)


if os.name == "nt":
    import msvcrt

    def _try_lock(fd: int) -> bool:
        os.lseek(fd, 0, os.SEEK_SET)
        try:
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
        except OSError:
            return False
        return True

    def _unlock(fd: int) -> None:
        os.lseek(fd, 0, os.SEEK_SET)
        msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)

else:
    import fcntl

    def _try_lock(fd: int) -> bool:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            return False
        return True

    def _unlock(fd: int) -> None:
        fcntl.flock(fd, fcntl.LOCK_UN)


# Agent file writes reuse the same lock and atomic replace.
locked = _locked
replace_file = _replace
create_file = _create_new


__all__ = [
    "CommitError",
    "commit",
    "commit_global",
    "commit_project",
    "create_file",
    "locked",
    "project_config_path",
    "replace_file",
    "revision",
    "validate_global",
    "validate_project",
]
