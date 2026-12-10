"""Profile issues: a bad entry or a broken profile is recorded, not raised.

An entry issue removes one agent from one profile. A profile issue removes a
profile and each profile that extends it. The loader keeps the rest.
"""

from __future__ import annotations

from collections.abc import Mapping

from refract.config.inspection import ConfigIssue, Scope, make_issue
from refract.config.models import ProfileDeclaration, ProfileFile, TargetSelection

ProfileIssues = dict[tuple[str, str | None], ConfigIssue]


def collect_issues(
    profiles: Mapping[str, ProfileFile], target_ids: set[str], scope: Scope
) -> ProfileIssues:
    """Find the entry issues and the empty profiles of one file."""
    issues: ProfileIssues = {}
    for profile_id, profile in profiles.items():
        if profile.is_empty():
            issues[(profile_id, None)] = make_issue("empty_profile", ("profiles", profile_id), scope)
        for agent, (code, loc) in profile.entry_errors().items():
            issues[(profile_id, agent)] = make_issue(code, ("profiles", profile_id, *loc), scope)
        for agent, selection in profile.agents().items():
            seen: set[str] = set()
            for index, target_id in enumerate(selection.targets):
                code = (
                    "unknown_target"
                    if target_id not in target_ids
                    else "duplicate_selection_target" if target_id in seen else None
                )
                if code is not None:
                    loc = ("profiles", profile_id, agent, "targets", index)
                    issues[(profile_id, agent)] = make_issue(code, loc, scope)
                    break
                seen.add(target_id)
    return issues


def declarations(
    profiles: Mapping[str, ProfileFile],
    issues: ProfileIssues,
    default_strategy: str,
) -> dict[str, ProfileDeclaration]:
    """Normalize each profile and leave out each entry that has an issue."""
    return {
        profile_id: ProfileDeclaration(
            profile.extends,
            {
                agent: TargetSelection(
                    tuple(selection.targets),
                    selection.timeout_s,
                    selection.reasoning,
                    (
                        selection.strategy
                        if "strategy" in selection.model_fields_set
                        else default_strategy
                    ),
                    tuple((selection.weights or {}).items()),
                )
                for agent, selection in profile.agents().items()
                if (profile_id, agent) not in issues
            },
        )
        for profile_id, profile in profiles.items()
    }


def with_descendants(declared: Mapping[str, ProfileDeclaration], root: str) -> set[str]:
    """The profile and each profile whose extends chain reaches it."""
    found = {root}
    grown = True
    while grown:
        grown = False
        for name, declaration in declared.items():
            if name not in found and declaration.extends in found:
                found.add(name)
                grown = True
    return found


def _entries(issues: ProfileIssues, profile: str | None) -> dict[str, ConfigIssue]:
    return {
        agent: issue for (name, agent), issue in issues.items() if name == profile and agent is not None
    }


def inherit_entry_issues(
    declared: Mapping[str, ProfileDeclaration],
    own: ProfileIssues,
    base: ProfileIssues,
) -> ProfileIssues:
    """Give a child the entry issues of its parent, unless the child maps the agent again.

    The caller has already removed each profile that is part of a cycle.
    """
    done: dict[str, dict[str, ConfigIssue]] = {}
    for start in declared:
        path: list[str] = []
        name: str | None = start
        while name is not None and name in declared and name not in done and name not in path:
            path.append(name)
            parent = declared[name].extends
            name = None if parent == path[-1] else parent
        for profile in reversed(path):
            declaration = declared[profile]
            parent = declaration.extends
            if parent is not None and parent in declared and parent != profile:
                inherited = done[parent]
            else:
                inherited = _entries(base, parent)
            merged = {a: i for a, i in inherited.items() if a not in declaration.agents}
            merged.update(_entries(own, profile))
            done[profile] = merged
    return {
        (profile, agent): issue for profile, entries in done.items() for agent, issue in entries.items()
    }
