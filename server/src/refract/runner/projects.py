"""Resolve a path to its registered project: the Git root inside Git, else the directory."""

from __future__ import annotations

import os
import sqlite3
import subprocess
import uuid
from pathlib import Path

from refract.config.models import DaemonConfig
from refract.models import OrchestrationError, ProjectView
from refract.store.database import Database


def _probe_error() -> OrchestrationError:
    return OrchestrationError(
        "Git could not inspect the project path.",
        code="invalid_path",
        next_action="Fix the Git error for this directory, or pass another project directory.",
    )


def git_toplevel(path: Path) -> Path | None:
    """Return the Git root of a directory, or None outside Git or without a git binary."""
    try:
        completed = subprocess.run(
            ["git", "-C", str(path), "rev-parse", "--show-toplevel"],
            capture_output=True, text=True, timeout=10, check=False,
            env={**os.environ, "LC_ALL": "C", "LANGUAGE": "C"},
        )
    except FileNotFoundError:
        return None
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise _probe_error() from exc
    if completed.returncode == 0 and completed.stdout.strip():
        return Path(completed.stdout.strip()).resolve()
    if "not a git repository" in (completed.stderr or "").lower():
        return None
    raise _probe_error()


def project_root(path: str | Path) -> Path:
    """Resolve the project root of a directory: its Git root inside Git, else the directory. Needs no database."""
    candidate = Path(path).expanduser()
    if not candidate.is_dir():
        raise OrchestrationError(
            "Project path is not an existing directory.",
            code="invalid_path",
            next_action="Pass an existing project directory.",
        )
    return git_toplevel(candidate) or candidate.resolve()


def resolve_project(database: Database, config: DaemonConfig, path: str) -> ProjectView:
    """Resolve the canonical project root idempotently."""
    resolved = project_root(path)
    config_path = getattr(config, "config_path", None)
    if config_path is not None and (
        resolved / ".refract" / "config.toml"
    ).resolve() == Path(config_path).resolve():
        raise OrchestrationError(
            "Project path holds the global Refract configuration.",
            code="invalid_path",
            next_action="Register the project's own directory instead.",
        )
    root = resolved.as_posix()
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
