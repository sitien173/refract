"""Serve the packaged Refract skills over MCP with the SEP-2640 skills extension."""

from __future__ import annotations

import hashlib
import json
import posixpath
import re
from pathlib import Path
from typing import Any

from mcp.server.extension import Extension, MethodBinding, ResourceBinding
from mcp.server.mcpserver.resources import TextResource
from mcp.shared.exceptions import MCPError
from mcp_types import RequestParams

IDENTIFIER = "io.modelcontextprotocol/skills"
DEFAULT_ROOT = Path(__file__).resolve().parents[2] / "skills"
MAX_FILE_BYTES = 100_000
MAX_SKILL_BYTES = 400_000
INVALID_PARAMS = -32602
CACHE_FIELDS = {"resultType": "complete", "ttlMs": 300_000, "cacheScope": "public"}

_KEY_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_-]*$")
_FENCE_RE = re.compile(r"^(```|~~~).*?^\1[^\n]*$", re.MULTILINE | re.DOTALL)
_INLINE_CODE_RE = re.compile(r"`[^`\n]*`")
_LINK_RE = re.compile(r"\]\(([^)\s]+)\)")
_SKIPPED_SCHEMES = ("http://", "https://", "mailto:")


class ListParams(RequestParams):
    cursor: str | None = None


class GetParams(RequestParams):
    uri: str


def parse_frontmatter(text: str, path: Path) -> dict[str, str]:
    """Read flat key: value frontmatter. Raise ValueError for any other YAML."""
    lines = text.splitlines()
    if not lines or lines[0] != "---":
        raise ValueError(f"{path}: SKILL.md must start with a --- frontmatter line")
    try:
        end = lines.index("---", 1)
    except ValueError:
        raise ValueError(f"{path}: frontmatter has no closing --- line") from None
    fields: dict[str, str] = {}
    for line in lines[1:end]:
        key, sep, value = line.partition(":")
        value = value.strip()
        if not sep or not _KEY_RE.match(key) or not value or value[0] in "[{|>&*!'":
            raise ValueError(f"{path}: frontmatter must hold only flat key: value lines, got {line!r}")
        if value.startswith('"'):
            try:
                value = json.loads(value)
            except json.JSONDecodeError:
                raise ValueError(f"{path}: frontmatter value of {key} is not one double-quoted string") from None
        fields[key] = value
    return fields


def _links(text: str) -> list[str]:
    text = _INLINE_CODE_RE.sub("", _FENCE_RE.sub("", text))
    return [m.group(1) for m in _LINK_RE.finditer(text)]


class SkillsExtension(Extension):
    """Load every skill file once and serve it from memory."""

    identifier = IDENTIFIER

    def __init__(self, root: Path | None = None) -> None:
        self.root = Path(root) if root is not None else DEFAULT_ROOT
        self.files: dict[str, bytes] = {}
        self.entries: dict[str, dict[str, Any]] = {}
        skill_dirs = sorted((p.parent for p in self.root.glob("*/SKILL.md")), key=lambda p: p.name)
        for skill_dir in skill_dirs:
            self._load_skill(skill_dir)
        for uri, data in self.files.items():
            self._check_links(uri, data)

    def _load_skill(self, skill_dir: Path) -> None:
        name = skill_dir.name
        skill_md = skill_dir / "SKILL.md"
        frontmatter = parse_frontmatter(skill_md.read_bytes().decode("utf-8"), skill_md)
        if frontmatter.get("name") != name:
            raise ValueError(f"{skill_md}: frontmatter name {frontmatter.get('name')!r} must equal folder name {name!r}")
        resources = []
        total = 0
        files = (p for p in skill_dir.rglob("*") if p.is_file())
        for path in sorted(files, key=lambda p: p.relative_to(skill_dir).as_posix()):
            data = path.read_bytes()
            if len(data) > MAX_FILE_BYTES:
                raise ValueError(f"{path}: file is {len(data)} bytes, over the {MAX_FILE_BYTES} byte limit")
            total += len(data)
            if total > MAX_SKILL_BYTES:
                raise ValueError(f"{path}: skill {name} is over the {MAX_SKILL_BYTES} byte limit")
            data.decode("utf-8")
            uri = f"skill://{name}/{path.relative_to(skill_dir).as_posix()}"
            self.files[uri] = data
            resources.append({"uri": uri, "digest": "sha256:" + hashlib.sha256(data).hexdigest(), "size": len(data)})
        entry_uri = f"skill://{name}/SKILL.md"
        self.entries[entry_uri] = {"uri": entry_uri, "frontmatter": frontmatter, "resources": resources}

    def _check_links(self, uri: str, data: bytes) -> None:
        base = uri.removeprefix("skill://")
        for target in _links(data.decode("utf-8")):
            target = target.split("#", 1)[0]
            if not target or target.startswith(_SKIPPED_SCHEMES):
                continue
            if target.startswith("skill://"):
                resolved = target
            else:
                joined = posixpath.normpath(posixpath.join(posixpath.dirname(base), target))
                if joined.split("/", 1)[0] != base.split("/", 1)[0]:
                    raise ValueError(f"{self._path(uri)}: relative link {target} leaves its skill")
                resolved = "skill://" + joined
            if resolved not in self.files:
                raise ValueError(f"{self._path(uri)}: link {target} names no served file")

    def _path(self, uri: str) -> Path:
        return self.root / uri.removeprefix("skill://")

    def settings(self) -> dict[str, Any]:
        return {}

    def resources(self) -> list[ResourceBinding]:
        return [
            ResourceBinding(TextResource(uri=uri, name=uri, mime_type="text/markdown", text=data.decode("utf-8")))
            for uri, data in self.files.items()
        ]

    def methods(self) -> list[MethodBinding]:
        return [
            MethodBinding("skills/list", ListParams, self._list, protocol_versions=None),
            MethodBinding("skills/get", GetParams, self._get, protocol_versions=None),
        ]

    async def _list(self, ctx: Any, params: ListParams) -> dict[str, Any]:
        return {"skills": list(self.entries.values()), **CACHE_FIELDS}

    async def _get(self, ctx: Any, params: GetParams) -> dict[str, Any]:
        entry = self.entries.get(params.uri)
        if entry is None:
            raise MCPError(INVALID_PARAMS, f"Unknown skill URI: {params.uri}")
        return {"skill": entry, **CACHE_FIELDS}
