"""Shared steps of the target, profile, and agent tools: scope files, strict commit, errors, size fit."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

from refract.api.mcp.responses import _fits_response, _json
from refract.config import DaemonConfig, load_config, load_project_config
from refract.config.edit import ConfigDocument, DocumentError
from refract.config.inspection import ConfigIssue, ConfigurationLoadError, sha256_bytes
from refract.config.models import CONFIG_FILE, REFRACT_DIR
from refract.config.write import CommitError, commit_global, commit_project, project_config_path
from refract.models import OrchestrationError, ProjectView
from refract.runtime import Runtime

Scope = Literal["global", "project"]
MAX_ISSUES_SHOWN = 10
RETRY_ACTION = "Call the tool again."


def fail(code: str, message: str, next_action: str = "Correct the request and call the tool again.") -> OrchestrationError:
    return OrchestrationError(message, code=code, next_action=next_action)


def describe_issues(issues: Sequence[ConfigIssue]) -> str:
    """The safe text and loc of each issue, cut to a short list."""
    shown = [f"{issue.msg} loc={'.'.join(str(part) for part in issue.loc)}" for issue in issues[:MAX_ISSUES_SHOWN]]
    if len(issues) > MAX_ISSUES_SHOWN:
        shown.append(f"{len(issues) - MAX_ISSUES_SHOWN} more")
    return "; ".join(shown)


def global_path(runtime: Runtime) -> Path:
    return runtime.config.config_path or runtime.config.home / CONFIG_FILE


def reject_arguments(action: str, **given: object) -> None:
    """Refuse an argument that the action does not accept."""
    extra = [name for name, value in given.items() if value]
    if extra:
        raise fail("invalid_request", f"{action} does not accept {', '.join(extra)}.")


def require(action: str, **needed: object) -> None:
    missing = [name for name, value in needed.items() if not value]
    if missing:
        raise fail("invalid_request", f"{action} requires {', '.join(missing)}.")


@dataclass(slots=True)
class ConfigFile:
    """One config file, read once. `revision` is None for a project file that does not exist yet."""

    runtime: Runtime
    project: ProjectView
    scope: Scope
    path: Path
    document: ConfigDocument
    revision: str | None

    def save(self) -> None:
        """Commit through the strict writer, then publish a global change to the running catalog."""
        data = self.document.dumps()
        try:
            if self.scope == "global":
                roots = [Path(project.root) for project in self.runtime.database.projects()]
                commit_global(self.path, data, self.revision or "", roots)
            else:
                commit_project(Path(self.project.root), data, self.revision)
        except CommitError as exc:
            raise commit_failure(exc) from exc
        if self.scope == "global":
            self.runtime.catalogs.publish()


def open_file(runtime: Runtime, project: ProjectView, scope: Scope) -> ConfigFile:
    path = global_path(runtime) if scope == "global" else project_config_path(Path(project.root))
    if scope == "project" and (path.parent.resolve() != Path(project.root).resolve() / REFRACT_DIR or path.is_symlink()):
        raise fail(
            "invalid_request", "The project config path must not use a symbolic link that leaves the checkout.",
            "Replace the link with a regular file or directory.",
        )
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        if scope == "global":
            raise fail("config_invalid", "The global config file is missing.", "Create the global config file by hand.") from None
        return ConfigFile(runtime, project, scope, path, ConfigDocument.parse(b""), None)
    except OSError as exc:
        raise fail("config_invalid", "The config file cannot be read.", "Check the file permissions.") from exc
    try:
        document = ConfigDocument.parse(data)
    except DocumentError as exc:
        where = f" at line {exc.line}, column {exc.col}" if exc.line else ""
        raise fail("config_invalid", f"The config file is not valid TOML{where}.", "Fix the file by hand.") from exc
    return ConfigFile(runtime, project, scope, path, document, sha256_bytes(data))


def commit_failure(exc: CommitError) -> OrchestrationError:
    if exc.code == "invalid":
        return fail(
            "config_invalid",
            f"The config is not valid: {describe_issues(exc.issues)}",
            "Correct the values at each loc and call the tool again.",
        )
    if exc.code in {"revision_conflict", "locked"}:
        return fail("revision_conflict", "The config file changed while the tool ran.", RETRY_ACTION)
    return fail("internal_error", "The config file could not be written.", "Check the file permissions, then retry once.")


def effective_config(runtime: Runtime, project: ProjectView, scope: Scope) -> DaemonConfig:
    """The config as the daemon reads it from disk: global, or global with the project overlay."""
    try:
        base = load_config(global_path(runtime))
        return base if scope == "global" else load_project_config(Path(project.root), base)
    except ConfigurationLoadError as exc:
        raise fail(
            "config_invalid", f"The config cannot be loaded: {describe_issues(exc.issues)}",
            "Fix the config file at each loc.",
        ) from exc


def fit_list(payload: dict[str, Any], key: str, items: list[Any]) -> dict[str, Any]:
    """Add as many items as fit under the response limit; `truncated` and `omitted` tell what was cut."""

    def build(count: int) -> dict[str, Any]:
        shown = {**payload, key: items[:count], "truncated": count < len(items)}
        if count < len(items):
            shown["omitted"] = len(items) - count
        return shown

    low, high = 0, len(items)
    while low < high:
        middle = (low + high + 1) // 2
        if _fits_response(_json(build(middle))):
            low = middle
        else:
            high = middle - 1
    return build(low)
