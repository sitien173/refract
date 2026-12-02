"""Write and delete agent files, and read an agent body from a temporary file.

This module uses the standard library only. Every write holds one lock for the scope's
agents directory, checks the exact bytes with the same parser that `load_catalog` uses, and
then writes with the atomic replace that the config writer uses.
"""

from __future__ import annotations

import hashlib
import os
import stat
import tempfile
from collections.abc import Sequence
from pathlib import Path

from refract.agents import (
    MAX_RENDERED_BYTES,
    AgentDefinition,
    AgentRenderError,
    Source,
    load_catalog,
    parse_agent,
    render_agent,
)
from refract.config.models import REFRACT_DIR, is_valid_agent_name
from refract.config.write import CommitError, create_file, locked, replace_file

MAX_BODY_BYTES = MAX_RENDERED_BYTES
LOCK_NAME = ".write"


class AgentFileError(Exception):
    """A refused agent file operation. `code` is invalid, not_found, already_exists, in_use, or a write code."""

    def __init__(self, code: str, message: str, *, loc: str = "", references: Sequence[str] = ()) -> None:
        super().__init__(message)
        self.code = code
        self.loc = loc
        self.references = tuple(references)


def agents_directory(home: Path, project_root: Path | None) -> Path:
    """The agents directory of the scope: global under the home, or project under .refract."""
    return (project_root / REFRACT_DIR if project_root is not None else home) / "agents"


def _confine(project_root: Path, directory: Path, name: str) -> None:
    """Refuse a project path that leaves `<repo>/.refract/agents` through a symbolic link."""
    allowed = project_root.resolve() / REFRACT_DIR / "agents"
    if directory.resolve() != allowed or (directory / f"{name}.md").is_symlink():
        raise AgentFileError(
            "invalid", "The project agent path must not use a symbolic link that leaves the checkout.", loc="path"
        )


def _lock_path(home: Path, project_root: Path | None, directory: Path, name: str) -> Path:
    """The scope lock path. The project lock file lives under the Refract home, so no lock file enters the checkout."""
    if project_root is None:
        return directory.resolve() / LOCK_NAME
    _confine(project_root, directory, name)
    locks = home / "locks"
    locks.mkdir(parents=True, exist_ok=True)
    return locks / ("agents-" + hashlib.sha256(str(directory.resolve()).encode()).hexdigest()[:16])


def check_name(name: str) -> None:
    """Reject a name that is not a valid agent name, so it cannot change the file path."""
    if not is_valid_agent_name(name):
        raise AgentFileError(
            "invalid", f"Invalid agent name {name!r}. Use lowercase letters, digits, and hyphens.", loc="name"
        )


def current_agent(home: Path, project_root: Path | None, name: str) -> AgentDefinition | None:
    """The valid agent whose file is in the scope, or None."""
    agent = load_catalog(home, project_root).agents.get(name)
    expected: Source = "project" if project_root is not None else "global"
    return agent if agent is not None and agent.source == expected else None


def fallback_references(home: Path, project_root: Path | None, name: str) -> list[str]:
    """Each `agents.<other>.fallback` of a valid agent that names the agent."""
    agents = load_catalog(home, project_root).agents
    return [f"agents.{other}.fallback" for other, agent in sorted(agents.items()) if agent.fallback == name and other != name]


def _file_text(name: str, description: str, body: str, rules: Sequence[str] | None, fallback: str | None) -> str:
    if len(description.splitlines()) != 1:
        raise AgentFileError("invalid", "The description must be one line of text.", loc="description")
    lines = ["---", f"name: {name}", f"description: {description}"]
    if rules is not None:
        lines.append(f"rules: [{', '.join(rules)}]")
    if fallback is not None:
        lines.append(f"fallback: {fallback}")
    return "\n".join([*lines, "---", "", body, ""])


def write_agent(
    home: Path,
    project_root: Path | None,
    *,
    name: str,
    description: str,
    body: str,
    rules: Sequence[str] | None,
    fallback: str | None,
    create: bool,
) -> Path:
    """Write `agents/<name>.md` in the scope. `create` refuses an existing file, and otherwise the file must exist."""
    check_name(name)
    description = description.strip()
    body = body.replace("\r\n", "\n").strip()
    text = _file_text(name, description, body, rules, fallback)
    directory = agents_directory(home, project_root)
    lock = _lock_path(home, project_root, directory, name)
    directory.mkdir(parents=True, exist_ok=True)
    target = directory.resolve() / f"{name}.md"
    try:
        with locked(lock):
            exists = target.is_file()
            if create and exists:
                raise AgentFileError("already_exists", f"Agent {name!r} already exists in this scope.")
            if not create and not exists:
                raise AgentFileError("not_found", f"Agent {name!r} has no file in this scope.")
            _check(home, project_root, name, text, target, (description, body, rules, fallback))
            data = text.encode("utf-8")
            if create:
                create_file(target, data)
            else:
                replace_file(target, data, stat.S_IMODE(target.stat().st_mode))
    except CommitError as exc:
        raise AgentFileError(exc.code, "Unable to write the agent file.") from exc
    return target


def _check(
    home: Path,
    project_root: Path | None,
    name: str,
    text: str,
    path: Path,
    wanted: tuple[str, str, Sequence[str] | None, str | None],
) -> None:
    catalog = load_catalog(home, project_root)
    invalid_rules = {issue.path.stem: issue for issue in catalog.issues if issue.path.parent.name == "rules"}
    source: Source = "project" if project_root is not None else "global"
    agent, issue = parse_agent(text, name, path, source, catalog.rules, invalid_rules)
    if issue is not None:
        raise AgentFileError("invalid", issue.msg, loc=".".join(str(part) for part in issue.loc[1:]))
    description, body, rules, fallback = wanted
    if agent is None or (agent.description, agent.body, agent.rules, agent.fallback) != (
        description, body, None if rules is None else tuple(rules), fallback
    ):
        raise AgentFileError("invalid", "The text cannot be stored as plain agent frontmatter.", loc="frontmatter")
    try:
        render_agent(agent, catalog.rules)
    except AgentRenderError as exc:
        raise AgentFileError("invalid", str(exc), loc="body") from exc


def delete_agent(home: Path, project_root: Path | None, name: str, references: Sequence[str] = ()) -> None:
    """Delete the agent file of the scope. Refuse while `references` or another agent's fallback names it."""
    check_name(name)
    directory = agents_directory(home, project_root)
    lock = _lock_path(home, project_root, directory, name)
    target = directory / f"{name}.md"
    if not target.is_file():
        raise AgentFileError("not_found", f"Agent {name!r} has no file in this scope.")
    try:
        with locked(lock):
            used = [*references, *fallback_references(home, project_root, name)]
            if used:
                raise AgentFileError("in_use", f"Agent {name!r} is still referenced.", references=used)
            target.unlink()
    except CommitError as exc:
        raise AgentFileError(exc.code, "Unable to delete the agent file.") from exc
    except FileNotFoundError as exc:
        raise AgentFileError("not_found", f"Agent {name!r} has no file in this scope.") from exc


def read_body_path(value: str) -> str:
    """Read an agent body from a regular UTF-8 file in the temporary directory, without following a link."""
    path = Path(value)
    if not path.is_absolute():
        raise AgentFileError("invalid", "body_path must be an absolute path.", loc="body_path")
    if not path.resolve().is_relative_to(Path(tempfile.gettempdir()).resolve()):
        raise AgentFileError("invalid", "body_path must be inside the temporary directory.", loc="body_path")
    try:
        info = path.lstat()
    except OSError as exc:
        raise AgentFileError("invalid", "body_path cannot be read.", loc="body_path") from exc
    if stat.S_ISLNK(info.st_mode):
        raise AgentFileError("invalid", "body_path must not be a symbolic link.", loc="body_path")
    if not stat.S_ISREG(info.st_mode):
        raise AgentFileError("invalid", "body_path must be a regular file.", loc="body_path")
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0))
        with os.fdopen(fd, "rb") as handle:
            data = handle.read(MAX_BODY_BYTES + 1)
    except OSError as exc:
        raise AgentFileError("invalid", "body_path cannot be read.", loc="body_path") from exc
    if len(data) > MAX_BODY_BYTES:
        raise AgentFileError("invalid", f"body_path is larger than {MAX_BODY_BYTES} bytes.", loc="body_path")
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise AgentFileError("invalid", "body_path is not valid UTF-8.", loc="body_path") from exc
