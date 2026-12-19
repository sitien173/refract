"""Resolve a path to its registered project by canonical Git root."""

from __future__ import annotations

import asyncio
import sqlite3
import subprocess
import uuid
from pathlib import Path

from refract.config.models import DaemonConfig
from refract.models import OrchestrationError, ProjectView
from refract.remote.paths import format_remote_path, parse_remote_path
from refract.remote.transport import RemoteError, call
from refract.store.database import Database


def git_root(path: str | Path) -> Path:
    """Resolve the canonical Git root of a path. Needs no database."""
    try:
        completed = subprocess.run(
            ["git", "-C", str(Path(path).expanduser()), "rev-parse", "--show-toplevel"],
            capture_output=True, text=True, timeout=10, check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        completed = None
    if completed is None or completed.returncode != 0 or not completed.stdout.strip():
        raise OrchestrationError(
            "Project path is not inside a Git repository.",
            code="invalid_path",
            next_action="Pass a path inside the project's Git repository.",
        )
    return Path(completed.stdout.strip()).resolve()


def remote_path_error(exc: RemoteError) -> OrchestrationError:
    if exc.code == "ssh_failed":
        return OrchestrationError(
            "Remote host could not be reached.", code="invalid_path",
            next_action="Check the SSH connection and retry.",
        )
    if exc.code == "python_missing":
        return OrchestrationError(f"{exc}.", code="invalid_path", next_action="Install python3 on the remote host and retry.")
    return OrchestrationError(
        "Project path is not inside a Git repository.", code="invalid_path",
        next_action="Pass a path inside the project's Git repository.",
    )


def resolve_project(database: Database, config: DaemonConfig, path: str) -> ProjectView:
    """Resolve the canonical Git root idempotently."""
    try:
        remote = parse_remote_path(path)
        if remote is not None:
            if remote.host not in config.remotes:
                raise OrchestrationError(
                    f"Remote {remote.host} is not declared.", code="invalid_path",
                    next_action="Add a [[remotes]] entry with this id to the Refract config.",
                )
            result = asyncio.run(call(config.remote_host(remote.host), "probe", {"path": remote.path}, timeout_s=10))
            root = format_remote_path(remote.host, str(result["git_root"]))
        else:
            resolved = git_root(path)
            config_path = getattr(config, "config_path", None)
            if config_path is not None and (resolved / ".refract" / "config.toml").resolve() == Path(config_path).resolve():
                raise OrchestrationError(
                    "Project path holds the global Refract configuration.",
                    code="invalid_path",
                    next_action="Register the project's own directory instead.",
                )
            root = resolved.as_posix()
    except OrchestrationError:
        raise
    except RemoteError as exc:
        raise remote_path_error(exc) from exc
    except ValueError as exc:
        raise OrchestrationError(
            "Project path is not inside a Git repository.", code="invalid_path",
            next_action="Pass a path inside the project's Git repository.",
        ) from exc
    existing = next((project for project in database.projects() if project.root == root), None)
    if existing is not None:
        return existing
    try:
        return database.upsert_project(project_id=str(uuid.uuid4()), root=root)
    except sqlite3.IntegrityError:
        existing = next((project for project in database.projects() if project.root == root), None)
        if existing is None:
            raise
        return existing
