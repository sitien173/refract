"""Config file loading, validation, and the project overlay."""

from __future__ import annotations

import os
import re
import tomllib
from dataclasses import replace
from pathlib import Path
from typing import Any

from pydantic import ValidationError

from refract.config.inspection import (
    ConfigIssue,
    ConfigSource,
    ConfigurationLoadError,
    Scope,
    issues_from_validation_error,
    make_issue,
    read_config_source,
)
from refract.config.models import (
    CONFIG_FILE,
    REFRACT_DIR,
    CheckpointConfig,
    ConfigFile,
    DaemonConfig,
    LoggingConfig,
    NotificationsConfig,
    ProfileDeclaration,
    ProfileFile,
    ProjectConfigFile,
    RetryPolicy,
    TargetConfig,
    TargetFile,
    TargetSelection,
    args_violation,
)
from refract.config.profile_issues import (
    ProfileIssues,
    collect_issues,
    inherit_entry_issues,
    with_descendants,
)
from refract.config.profile_issues import (
    declarations as valid_declarations,
)
from refract.config.workspace_setup import SetupCommand, WorkspaceSetup, WorkspaceSetupFile

_ARGS_MESSAGES = {
    "args_nul": "args cannot contain NUL bytes",
    "args_reserved_token": "args cannot contain the reserved '--' token",
    "args_workspace_override": "args cannot override the workspace root",
}


class ProfileResolutionError(ValueError):
    """A profile chain error; ``code`` and ``profile`` locate it in the file."""

    def __init__(self, code: str, profile: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.profile = profile


def refract_home() -> Path:
    override = os.environ.get("REFRACT_HOME", "").strip()
    return Path(override).expanduser() if override else Path.home() / REFRACT_DIR


def validate_target_args(
    target_id: str,
    backend: str,
    args: tuple[str, ...],
) -> None:
    """Reject argv that can override transport or workspace boundaries."""
    if not all(isinstance(value, str) for value in args):
        raise ValueError(f"Target {target_id!r} args must contain only strings")
    code = args_violation(backend, args)
    if code is not None:
        label = "Codex target" if code == "args_workspace_override" else "Target"
        raise ValueError(f"{label} {target_id!r} {_ARGS_MESSAGES[code]}")


# Profile resolution


def _snapshot_base(
    profile_id: str,
    parent: str,
    declarations: dict[str, ProfileDeclaration],
    snapshots: dict[str, dict[str, TargetSelection]] | None,
) -> dict[str, TargetSelection] | None:
    """Return the inherited base when the chain ends at ``parent``.

    ``None`` means ``parent`` is declared here and the walk continues into it.
    """
    unknown = ProfileResolutionError(
        "unknown_parent", profile_id, f"Profile {profile_id!r} extends unknown parent {parent!r}"
    )
    if parent == profile_id:
        if snapshots is None:
            raise ProfileResolutionError(
                "profile_cycle", profile_id, f"Profile inheritance cycle: {profile_id} -> {profile_id}"
            )
        if profile_id in snapshots:
            return dict(snapshots[profile_id])
        raise unknown
    if parent in declarations:
        return None
    if snapshots is not None and parent in snapshots:
        return dict(snapshots[parent])
    raise unknown


def _walk_profile_chain(
    start_profile: str,
    declarations: dict[str, ProfileDeclaration],
    snapshots: dict[str, dict[str, TargetSelection]] | None,
    memo: dict[str, dict[str, TargetSelection]],
) -> tuple[list[str], dict[str, TargetSelection]]:
    path: list[str] = []
    path_index: dict[str, int] = {}
    profile_id = start_profile
    while True:
        if profile_id in memo:
            return path, dict(memo[profile_id])
        if profile_id in path_index:
            cycle = path[path_index[profile_id]:] + [profile_id]
            raise ProfileResolutionError(
                "profile_cycle", profile_id, f"Profile inheritance cycle: {' -> '.join(cycle)}"
            )
        declaration = declarations[profile_id]
        path_index[profile_id] = len(path)
        path.append(profile_id)
        parent = declaration.extends
        if parent is None:
            return path, {}
        base = _snapshot_base(profile_id, parent, declarations, snapshots)
        if base is not None:
            return path, base
        profile_id = parent


def _resolve_profile_maps(
    declarations: dict[str, ProfileDeclaration],
    *,
    snapshots: dict[str, dict[str, TargetSelection]] | None = None,
) -> dict[str, dict[str, TargetSelection]]:
    memo: dict[str, dict[str, TargetSelection]] = {}
    for start_profile in declarations:
        if start_profile in memo:
            continue
        path, resolved = _walk_profile_chain(start_profile, declarations, snapshots, memo)
        for profile_id in reversed(path):
            resolved = dict(resolved)
            resolved.update(declarations[profile_id].agents)
            memo[profile_id] = resolved
    return memo


def _resolve_tolerant(
    profiles: dict[str, ProfileFile],
    target_ids: set[str],
    scope: Scope,
    default_strategy: str,
    base: DaemonConfig | None = None,
) -> tuple[dict[str, ProfileDeclaration], dict[str, dict[str, TargetSelection]], ProfileIssues]:
    """Resolve what can be resolved. Each problem becomes an entry in the returned issues."""
    own = collect_issues(profiles, target_ids, scope)
    declared = valid_declarations(profiles, own, default_strategy)
    base_issues = base.profile_issues if base else {}
    issues: ProfileIssues = {}
    live = dict(declared)

    def drop(root: str, issue: ConfigIssue) -> None:
        for name in with_descendants(live, root):
            issues[(name, None)] = issue
            del live[name]

    for (name, agent), issue in own.items():
        if agent is None:
            drop(name, issue)
    while True:
        try:
            resolved = _resolve_profile_maps(live, snapshots=base.profiles if base else None)
            break
        except ProfileResolutionError as exc:
            parent = live[exc.profile].extends
            issue = (
                base_issues.get((parent, None))
                if exc.code == "unknown_parent" and parent is not None
                else None
            )
            drop(exc.profile, issue or make_issue(exc.code, ("profiles", exc.profile, "extends"), scope))
    entries = inherit_entry_issues(live, own, base_issues)
    issues.update(entries)
    routes = {
        name: {agent: sel for agent, sel in mapping.items() if (name, agent) not in entries}
        for name, mapping in resolved.items()
    }
    return declared, routes, issues


# Runtime values


def _target(item: TargetFile) -> TargetConfig:
    return TargetConfig(
        id=item.id,
        backend=item.backend,
        model=item.model,
        backend_profile=item.backend_profile,
        reasoning=item.reasoning,
        system_prompt=item.system_prompt,
        args=tuple(item.args),
        max_concurrency=item.max_concurrency,
        retry=RetryPolicy(item.retry.attempts, tuple(item.retry.codes), tuple(item.retry.patterns)),
        env=dict(item.env),
    )


def _log_path(file: str | None, home: Path) -> Path | None:
    if file is None:
        return None
    candidate = Path(file).expanduser()
    return candidate if candidate.is_absolute() else home / candidate


def _workspace_setup(item: WorkspaceSetupFile) -> WorkspaceSetup:
    return WorkspaceSetup(
        root=item.root,
        copy=tuple(item.copy),
        commands=tuple(SetupCommand(cwd=cmd.cwd, argv=tuple(cmd.argv)) for cmd in item.commands),
        timeout_s=item.timeout_s,
    )


# Source handling


def _source_error(
    issue: ConfigIssue, path: Path, source: ConfigSource | None
) -> ConfigurationLoadError:
    return ConfigurationLoadError(
        (issue,),
        path=path,
        revision=source.revision if source else "",
        modification_time=source.modification_time if source else "",
        attempted_at=source.loaded_at if source else "",
    )


def _parse(data: bytes, path: Path, source: ConfigSource | None, scope: Scope) -> dict[str, Any]:
    try:
        return tomllib.loads(data.decode("utf-8"))
    except UnicodeDecodeError as exc:
        issue = make_issue(
            "invalid_utf8", scope=scope, msg=f"Invalid config file: {path}: invalid UTF-8"
        )
        raise _source_error(issue, path, source) from exc
    except tomllib.TOMLDecodeError as exc:
        # Keep the parser location; the rest of its text can echo source content.
        where = re.search(r"\(at line (\d+), column (\d+)\)", str(exc))
        text = f"Invalid TOML syntax (at line {where.group(1)}, column {where.group(2)})" if where else "Invalid TOML syntax"
        raise _source_error(make_issue("toml_syntax", scope=scope, msg=text), path, source) from exc


def _validate(model: type, raw: dict[str, Any], path: Path, source: ConfigSource | None, scope: Scope) -> Any:
    try:
        return model.model_validate(raw)
    except ValidationError as exc:
        issues = issues_from_validation_error(exc, scope)
        raise ConfigurationLoadError(
            issues,
            path=path,
            revision=source.revision if source else "",
            modification_time=source.modification_time if source else "",
            attempted_at=source.loaded_at if source else "",
        ) from exc


def _raise_issues(issues: list[ConfigIssue], path: Path, source: ConfigSource | None) -> None:
    if issues:
        raise ConfigurationLoadError(
            tuple(issues),
            path=path,
            revision=source.revision if source else "",
            modification_time=source.modification_time if source else "",
            attempted_at=source.loaded_at if source else "",
        )


# Global config


def load_config(path: Path | None = None) -> DaemonConfig:
    home = refract_home()
    config_path = path or home / CONFIG_FILE
    try:
        source = read_config_source(config_path)
    except FileNotFoundError as exc:
        issue = make_issue("missing_file", msg=f"Missing config file: {config_path}")
        raise _source_error(issue, config_path, None) from exc
    except OSError as exc:
        issue = make_issue("unreadable_file", msg=f"Unable to read config file: {config_path}")
        raise _source_error(issue, config_path, None) from exc
    return _load_config_source(config_path, home, source)


def _load_config_source(config_path: Path, home: Path, source: ConfigSource) -> DaemonConfig:
    raw = _parse(source.data, config_path, source, "global")
    parsed: ConfigFile = _validate(ConfigFile, raw, config_path, source, "global")
    targets = tuple(_target(item) for item in parsed.targets)
    issues: list[ConfigIssue] = []
    seen: set[str] = set()
    for index, target in enumerate(targets):
        if target.id in seen:
            issues.append(make_issue("duplicate_target", ("targets", index)))
        seen.add(target.id)
    daemon = parsed.daemon
    declarations, profiles, profile_issues = _resolve_tolerant(
        parsed.profiles, seen, "global", daemon.default_strategy
    )
    default_profile = daemon.default_profile
    if not issues and default_profile not in parsed.profiles:
        issues.append(make_issue("unknown_default_profile", ("daemon", "default_profile")))
    _raise_issues(issues, config_path, source)
    return DaemonConfig(
        home=home,
        config_path=config_path,
        config_revision=source.revision,
        config_modification_time=source.modification_time,
        config_loaded_at=source.loaded_at,
        host=daemon.host,
        port=daemon.port,
        max_jobs=daemon.max_jobs,
        default_profile=default_profile,
        targets=targets,
        profiles=profiles,
        profile_declarations=declarations,
        profile_issues=profile_issues,
        logging=LoggingConfig(
            level=parsed.logging.level,
            file=_log_path(parsed.logging.file, home),
            max_bytes=parsed.logging.max_bytes,
            backup_count=parsed.logging.backup_count,
        ),
        notifications=NotificationsConfig(enabled=parsed.notifications.enabled),
        checkpoint=CheckpointConfig(
            max_bytes=parsed.checkpoint.max_bytes,
            max_file_bytes=parsed.checkpoint.max_file_bytes,
            exclude=tuple(parsed.checkpoint.exclude),
            patch_exclude=tuple(parsed.checkpoint.patch_exclude),
        ),
        breaker_failure_threshold=daemon.breaker_failure_threshold,
        breaker_base_cooldown_s=daemon.breaker_base_cooldown_s,
        breaker_max_cooldown_s=daemon.breaker_max_cooldown_s,
        ask_timeout_s=daemon.ask_timeout_s,
        mcp_auth=daemon.mcp_auth,
        remote_access=daemon.remote_access,
        quota_threshold_percent=daemon.quota_threshold_percent,
        quota_poll_interval_s=daemon.quota_poll_interval_s,
        default_strategy=daemon.default_strategy,
        session_ask_timeout_s=daemon.session_ask_timeout_s,
        host_job_lease_s=daemon.host_job_lease_s,
        telegram_user_id=parsed.telegram.user_id if parsed.telegram else None,
        workspace_setup=tuple(_workspace_setup(item) for item in parsed.workspace_setup),
    )


# Project overlay


def load_project_config(
    project_root: Path, base: DaemonConfig, data: bytes | None = None
) -> DaemonConfig:
    """Load a project overlay from disk, or from candidate bytes when given."""
    return _load_project_config_values(project_root, base, data)


def _project_targets(
    parsed: ProjectConfigFile, base: DaemonConfig
) -> tuple[list[TargetConfig], list[ConfigIssue]]:
    targets = list(base.targets)
    index_by_id = {target.id: index for index, target in enumerate(base.targets)}
    issues: list[ConfigIssue] = []
    seen: set[str] = set()
    for position, item in enumerate(parsed.targets or []):
        loc = ("targets", position, "id")
        if item.id not in index_by_id:
            issues.append(make_issue("project_unknown_target", loc, "project"))
        elif item.id in seen:
            issues.append(make_issue("project_duplicate_target", loc, "project"))
        else:
            index = index_by_id[item.id]
            targets[index] = replace(targets[index], env={**targets[index].env, **item.env})
        seen.add(item.id)
    return targets, issues


def _load_project_config_values(
    project_root: Path, base: DaemonConfig, data: bytes | None
) -> DaemonConfig:
    path = project_root / REFRACT_DIR / CONFIG_FILE
    if data is None:
        try:
            data = path.read_bytes()
        except FileNotFoundError:
            return base
    raw = _parse(data, path, None, "project")
    if "workspace_setup" in raw:
        raise _source_error(
            make_issue(
                "extra_forbidden",
                ("workspace_setup",),
                "project",
                msg="[[workspace_setup]] is only accepted in the global config",
            ),
            path,
            None,
        )
    parsed: ProjectConfigFile = _validate(ProjectConfigFile, raw, path, None, "project")
    targets, issues = _project_targets(parsed, base)
    _raise_issues(issues, path, None)
    profiles = {profile_id: dict(mapping) for profile_id, mapping in base.profiles.items()}
    declarations = dict(base.profile_declarations)
    profile_issues = dict(base.profile_issues)
    if parsed.profiles is not None:
        project_declared, resolved, found = _resolve_tolerant(
            parsed.profiles,
            {target.id for target in targets},
            "project",
            base.default_strategy,
            base,
        )
        for name in parsed.profiles:
            profiles.pop(name, None)
        profile_issues = {key: issue for key, issue in profile_issues.items() if key[0] not in parsed.profiles}
        profile_issues.update(found)
        profiles.update(resolved)
        declarations.update(project_declared)
    checkpoint = base.checkpoint
    if parsed.checkpoint is not None:
        checkpoint = replace(
            checkpoint,
            exclude=(*checkpoint.exclude, *parsed.checkpoint.exclude),
            patch_exclude=(*checkpoint.patch_exclude, *parsed.checkpoint.patch_exclude),
        )
    return replace(
        base,
        checkpoint=checkpoint,
        targets=tuple(targets),
        profiles=profiles,
        profile_declarations=declarations,
        profile_issues=profile_issues,
    )


def resolve_target_environment(
    catalog: DaemonConfig,
    target: TargetConfig | str,
) -> dict[str, str]:
    """Return the literal environment overrides configured for a target."""
    if isinstance(target, str):
        resolved = next((item for item in catalog.targets if item.id == target), None)
        if resolved is None:
            raise ValueError("Unknown target")
        return dict(resolved.env)
    return dict(target.env)
