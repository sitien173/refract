"""Agent and rule catalog loading, rendering, and starter file seeding."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

from refract.config.models import NAME_PATTERN, REFRACT_DIR, is_valid_agent_name
from refract.logging_setup import get_logger

log = get_logger("agents")

MAX_RENDERED_BYTES = 24_000

Source = Literal["global", "project"]
Loc = tuple[str | int, ...]


class AgentRenderError(ValueError):
    """Raised when rendering an agent's instructions fails validation."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


@dataclass(slots=True, frozen=True)
class AgentDefinition:
    """Validated agent definition loaded from a markdown file."""

    name: str
    description: str
    source: Source
    rules: tuple[str, ...] | None
    body: str
    path: Path
    fallback: str | None = None


@dataclass(slots=True, frozen=True)
class RuleDefinition:
    """Validated rule definition loaded from a markdown file."""

    name: str
    source: Source
    body: str
    path: Path


@dataclass(slots=True, frozen=True)
class AgentIssue:
    """One validation or load error for an agent or rule file."""

    path: Path
    loc: Loc
    code: str
    msg: str
    hint: str


@dataclass(slots=True, frozen=True)
class AgentCatalog:
    """Loaded agents, rules, and validation issues."""

    agents: dict[str, AgentDefinition]
    rules: dict[str, RuleDefinition]
    issues: tuple[AgentIssue, ...]


def _collect_md_files(
    home: Path,
    project_root: Path | None,
    subdir: str,
) -> dict[str, tuple[Path, Source]]:
    files: dict[str, tuple[Path, Source]] = {}
    roots: list[tuple[Path, Source]] = [(home / subdir, "global")]
    if project_root is not None:
        roots.append((project_root / REFRACT_DIR / subdir, "project"))

    for directory, source in roots:
        if not directory.is_dir():
            continue
        for entry in sorted(directory.iterdir()):
            if entry.is_file() and entry.suffix == ".md":
                files[entry.stem] = (entry, source)
    return files


def _make_issue(
    path: Path,
    loc: Loc,
    msg: str,
    hint: str = "Fix the file named in loc.",
    code: str = "config_invalid",
) -> AgentIssue:
    return AgentIssue(path=path, loc=loc, code=code, msg=msg, hint=hint)


def _read_utf8(path: Path) -> str | AgentIssue:
    try:
        return path.read_text(encoding="utf-8-sig")
    except UnicodeDecodeError:
        return _make_issue(
            path,
            (str(path),),
            "File is not valid UTF-8.",
            hint="Save the file as UTF-8.",
        )
    except OSError as exc:
        return _make_issue(
            path,
            (str(path),),
            f"Cannot read file: {exc}",
            hint="Check file permissions.",
        )


def _split_frontmatter(text: str) -> tuple[list[str] | None, str, bool]:
    """Return (frontmatter_lines, body, unclosed).

    Returns (None, text, False) when no leading '---' fence is present.
    Returns (None, text, True) when a leading '---' fence has no closing '---'.
    """
    lines = text.splitlines()
    if not lines or lines[0].rstrip() != "---":
        return None, text, False
    for index in range(1, len(lines)):
        if lines[index].rstrip() == "---":
            body = "\n".join(lines[index + 1 :]).strip()
            return lines[1:index], body, False
    return None, text, True


def _unquote(value: str) -> str:
    stripped = value.strip()
    if len(stripped) >= 2 and stripped[0] == stripped[-1] and stripped[0] in {"'", '"'}:
        return stripped[1:-1]
    return stripped


def _parse_inline_list(raw: str) -> list[str] | None:
    inner = raw[1:-1].strip()
    if not inner:
        return []
    items: list[str] = []
    for part in inner.split(","):
        item = _unquote(part)
        if not item:
            return None
        items.append(item)
    return items


def _parse_frontmatter_mapping(
    lines: list[str],
    path: Path,
) -> tuple[dict[str, str | list[str]], AgentIssue | None]:
    data: dict[str, str | list[str]] = {}
    allowed_keys = {"name", "description", "rules", "fallback"}
    index = 0
    while index < len(lines):
        raw_line = lines[index]
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            index += 1
            continue
        if ":" not in raw_line or raw_line.startswith((" ", "\t", "-")):
            return {}, _make_issue(
                path,
                (str(path), "frontmatter"),
                (
                    "Unsupported YAML frontmatter; only plain key: value scalars "
                    "and a rules list in [a, b] or - a form are supported."
                ),
            )
        key, raw_value = raw_line.split(":", 1)
        key = key.strip()
        if key not in allowed_keys:
            return {}, _make_issue(
                path,
                (str(path), "frontmatter", key),
                f"Unsupported frontmatter key '{key}'.",
            )
        if key in data:
            return {}, _make_issue(
                path,
                (str(path), "frontmatter", key),
                f"Duplicate frontmatter key '{key}'.",
            )
        value_text = raw_value.strip()
        if key == "rules":
            if value_text.startswith("[") and value_text.endswith("]"):
                parsed = _parse_inline_list(value_text)
                if parsed is None:
                    return {}, _make_issue(
                        path,
                        (str(path), "frontmatter", "rules"),
                        "Invalid inline rules list.",
                    )
                data["rules"] = parsed
                index += 1
                continue
            if value_text:
                return {}, _make_issue(
                    path,
                    (str(path), "frontmatter", "rules"),
                    "rules must be a list.",
                )
            items: list[str] = []
            index += 1
            while index < len(lines):
                item_line = lines[index].strip()
                if not item_line or item_line.startswith("#"):
                    index += 1
                    continue
                if item_line.startswith("- "):
                    item = _unquote(item_line[2:])
                    if not item:
                        return {}, _make_issue(
                            path,
                            (str(path), "frontmatter", "rules"),
                            "Rule entry cannot be empty.",
                        )
                    items.append(item)
                    index += 1
                    continue
                break
            if not items:
                return {}, _make_issue(
                    path,
                    (str(path), "frontmatter", "rules"),
                    "rules list is empty; use 'rules: []' for no rules.",
                )
            data["rules"] = items
            continue

        if value_text in {">", "|", ">-", "|-"}:
            return {}, _make_issue(
                path,
                (str(path), "frontmatter", key),
                (
                    "Unsupported YAML frontmatter; only plain key: value scalars "
                    "and a rules list in [a, b] or - a form are supported."
                ),
            )
        data[key] = _unquote(value_text)
        index += 1
    return data, None


def _load_rule(
    stem: str,
    path: Path,
    source: Source,
) -> tuple[RuleDefinition | None, AgentIssue | None]:
    if not NAME_PATTERN.fullmatch(stem):
        return None, _make_issue(
            path,
            (str(path), "name"),
            "Rule file name must match [a-z0-9][a-z0-9-]{0,63}.",
        )
    content = _read_utf8(path)
    if isinstance(content, AgentIssue):
        return None, content
    _, body, unclosed = _split_frontmatter(content)
    if unclosed:
        return None, _make_issue(
            path,
            (str(path), "frontmatter"),
            "Unclosed YAML frontmatter in rule file.",
        )
    return RuleDefinition(name=stem, source=source, body=body.strip(), path=path), None


def _load_agent(
    stem: str,
    path: Path,
    source: Source,
    rules: Mapping[str, RuleDefinition],
    invalid_rules: Mapping[str, AgentIssue],
) -> tuple[AgentDefinition | None, AgentIssue | None]:
    content = _read_utf8(path)
    if isinstance(content, AgentIssue):
        return None, content
    return parse_agent(content, stem, path, source, rules, invalid_rules)


def parse_agent(
    content: str,
    stem: str,
    path: Path,
    source: Source,
    rules: Mapping[str, RuleDefinition],
    invalid_rules: Mapping[str, AgentIssue],
) -> tuple[AgentDefinition | None, AgentIssue | None]:
    """Run every agent file check on text that is not yet on disk."""
    fm_lines, body, unclosed = _split_frontmatter(content)
    if fm_lines is None or unclosed:
        return None, _make_issue(
            path,
            (str(path), "frontmatter"),
            "Agent file must start with a closed '---' YAML frontmatter block.",
        )
    data, issue = _parse_frontmatter_mapping(fm_lines, path)
    if issue is not None:
        return None, issue

    name = data.get("name")
    if not isinstance(name, str) or not name:
        return None, _make_issue(
            path,
            (str(path), "name"),
            "Agent frontmatter requires a non-empty 'name'.",
        )
    if not NAME_PATTERN.fullmatch(name):
        return None, _make_issue(
            path,
            (str(path), "name"),
            "Agent name must match [a-z0-9][a-z0-9-]{0,63}.",
        )
    if not is_valid_agent_name(name):
        return None, _make_issue(
            path,
            (str(path), "name"),
            f"Agent name '{name}' is a removed workflow name.",
            "Rename the agent: implement -> worker-implement, review -> code-review, "
            "consult -> adviser, other -> general.",
        )
    if name != stem:
        return None, _make_issue(
            path,
            (str(path), "name"),
            f"Agent name '{name}' must equal file stem '{stem}'.",
        )

    description = data.get("description")
    if not isinstance(description, str) or not description:
        return None, _make_issue(
            path,
            (str(path), "description"),
            "Agent frontmatter requires a non-empty 'description'.",
        )

    fallback = data.get("fallback")
    if fallback is not None and (
        not isinstance(fallback, str) or not is_valid_agent_name(fallback) or fallback == name
    ):
        return None, _make_issue(
            path,
            (str(path), "fallback"),
            "Agent fallback must name another valid agent.",
        )

    raw_rules = data.get("rules")
    resolved_rules: tuple[str, ...] | None = None
    if raw_rules is not None:
        if not isinstance(raw_rules, list):
            return None, _make_issue(
                path,
                (str(path), "rules"),
                "Agent rules must be a list.",
            )
        seen_rules: set[str] = set()
        for rule_name in raw_rules:
            if rule_name in seen_rules:
                return None, _make_issue(
                    path,
                    (str(path), "rules"),
                    f"Duplicate rule '{rule_name}'.",
                )
            seen_rules.add(rule_name)
            if rule_name in invalid_rules:
                return None, _invalid_rule_issue(path, invalid_rules[rule_name])
            if rule_name not in rules:
                return None, _make_issue(
                    path,
                    (str(path), "rules", rule_name),
                    f"Unknown rule '{rule_name}'.",
                )
        resolved_rules = tuple(raw_rules)
    elif invalid_rules:
        # An agent without `rules` gets every rule, so a broken rule file must not drop out silently.
        return None, _invalid_rule_issue(path, next(iter(invalid_rules.values())))

    return (
        AgentDefinition(
            name=name,
            description=description,
            source=source,
            rules=resolved_rules,
            body=body.strip(),
            path=path,
            fallback=fallback,
        ),
        None,
    )


def _invalid_rule_issue(agent_path: Path, rule_issue: AgentIssue) -> AgentIssue:
    return _make_issue(
        agent_path,
        (str(agent_path), "rules", rule_issue.path.stem),
        f"Rule file {rule_issue.path.as_posix()} is invalid: {rule_issue.msg}",
        "Fix the rule file, or list only valid rules in the agent's rules.",
    )


def load_catalog(
    home: Path,
    project_root: Path | None = None,
) -> AgentCatalog:
    """Load and validate global and project agents and rules."""
    issues: list[AgentIssue] = []
    rules: dict[str, RuleDefinition] = {}
    invalid_rules: dict[str, AgentIssue] = {}
    for stem, (path, source) in sorted(
        _collect_md_files(home, project_root, "rules").items()
    ):
        rule, issue = _load_rule(stem, path, source)
        if issue is not None:
            issues.append(issue)
            invalid_rules[stem] = issue
        elif rule is not None:
            rules[stem] = rule

    agents: dict[str, AgentDefinition] = {}
    for stem, (path, source) in sorted(
        _collect_md_files(home, project_root, "agents").items()
    ):
        agent, issue = _load_agent(stem, path, source, rules, invalid_rules)
        if issue is not None:
            issues.append(issue)
        elif agent is not None:
            agents[stem] = agent

    return AgentCatalog(agents=agents, rules=rules, issues=tuple(issues))


def render_agent(
    agent: AgentDefinition,
    rules: Mapping[str, RuleDefinition],
) -> str:
    """Render an agent body and its resolved rules into instruction text."""
    if agent.rules is None:
        rule_names = tuple(sorted(rules))
    else:
        rule_names = agent.rules

    sections: list[str] = []
    body = agent.body.strip()
    if body:
        sections.append(body)

    for rule_name in rule_names:
        rule = rules.get(rule_name)
        if rule is None:
            raise AgentRenderError(
                "config_invalid",
                f"Agent '{agent.name}' references unknown rule '{rule_name}'.",
            )
        rule_body = rule.body.strip()
        if rule_body:
            sections.append(f"## Rule: {rule.name}\n\n{rule_body}")
        else:
            sections.append(f"## Rule: {rule.name}")

    rendered = "\n\n".join(sections)
    encoded_size = len(rendered.encode("utf-8"))
    if encoded_size > MAX_RENDERED_BYTES:
        raise AgentRenderError(
            "config_invalid",
            (
                f"Agent '{agent.name}' rendered instructions are {encoded_size} UTF-8 bytes, "
                f"exceeding the {MAX_RENDERED_BYTES}-byte limit."
            ),
        )
    return rendered


_STARTER_ROOT = Path(__file__).resolve().parent / "starter"


def seed_starter_files(home: Path) -> None:
    """Copy starter agents and rules into missing subdirectories of home."""
    for subdir in ("agents", "rules"):
        target_dir = home / subdir
        if target_dir.exists():
            continue
        source_dir = _STARTER_ROOT / subdir
        if not source_dir.is_dir():
            continue
        try:
            target_dir.mkdir(parents=True, exist_ok=True)
            for entry in sorted(source_dir.iterdir()):
                if entry.is_file() and entry.suffix == ".md":
                    (target_dir / entry.name).write_bytes(entry.read_bytes())
        except OSError as exc:
            log.warning(
                "Failed to seed starter %s directory %s: %s",
                subdir,
                target_dir,
                exc,
                extra={"event": "starter_seed_failed"},
            )
