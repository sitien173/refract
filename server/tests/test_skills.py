"""Unit tests for the MCP skills extension loader and protocol handlers."""

from __future__ import annotations

import asyncio
import hashlib
from pathlib import Path

import pytest
from mcp.shared.exceptions import MCPError

from refract.api.mcp.skills import (
    IDENTIFIER,
    MAX_FILE_BYTES,
    MAX_SKILL_BYTES,
    GetParams,
    ListParams,
    SkillsExtension,
)

SKILL_NAMES = {
    "brainstorming",
    "coordinating-multi-model-work",
    "debugging-with-runtime-evidence",
    "executing-plans",
    "executing-plans-autonomously",
    "using-git-worktrees",
    "using-refract",
    "verifying-before-completion",
    "writing-plans",
}


def _skill(root: Path, name: str, body: str = "# Body\n", frontmatter: str | None = None) -> Path:
    folder = root / name
    folder.mkdir(parents=True, exist_ok=True)
    fm = frontmatter if frontmatter is not None else f'name: {name}\ndescription: "Use when \\"quoted\\": yes."'
    (folder / "SKILL.md").write_text(f"---\n{fm}\n---\n\n{body}", encoding="utf-8", newline="\n")
    return folder


def test_packaged_skills_load() -> None:
    ext = SkillsExtension()
    assert {entry["frontmatter"]["name"] for entry in ext.entries.values()} == SKILL_NAMES
    assert ext.identifier == IDENTIFIER == "io.modelcontextprotocol/skills"
    assert ext.settings() == {}


def test_entry_digest_size_and_uris(tmp_path: Path) -> None:
    folder = _skill(tmp_path, "alpha", "See [ref](refs/a.md) and [other](skill://beta/SKILL.md).\n")
    (folder / "refs").mkdir()
    (folder / "refs" / "a.md").write_bytes(b"# A\n[back](../SKILL.md)\n")
    _skill(tmp_path, "beta")
    ext = SkillsExtension(tmp_path)
    entry = ext.entries["skill://alpha/SKILL.md"]
    assert entry["frontmatter"] == {"name": "alpha", "description": 'Use when "quoted": yes.'}
    uris = [item["uri"] for item in entry["resources"]]
    assert uris == ["skill://alpha/SKILL.md", "skill://alpha/refs/a.md"]
    for item in entry["resources"]:
        data = ext.files[item["uri"]]
        assert item["size"] == len(data)
        assert item["digest"] == "sha256:" + hashlib.sha256(data).hexdigest()
        assert "\\" not in item["uri"]


def test_resources_serve_loaded_text(tmp_path: Path) -> None:
    _skill(tmp_path, "alpha")
    ext = SkillsExtension(tmp_path)
    [binding] = ext.resources()
    resource = binding.resource
    assert str(resource.uri) == "skill://alpha/SKILL.md"
    assert resource.mime_type == "text/markdown"
    assert resource.text.encode("utf-8") == ext.files["skill://alpha/SKILL.md"]


def test_list_and_get_handlers(tmp_path: Path) -> None:
    _skill(tmp_path, "alpha")
    ext = SkillsExtension(tmp_path)
    methods = {binding.method: binding for binding in ext.methods()}
    assert set(methods) == {"skills/list", "skills/get"}
    assert all(binding.protocol_versions is None for binding in methods.values())
    listed = asyncio.run(ext._list(None, ListParams()))
    assert listed == {
        "skills": [ext.entries["skill://alpha/SKILL.md"]],
        "resultType": "complete",
        "ttlMs": 300_000,
        "cacheScope": "public",
    }
    got = asyncio.run(ext._get(None, GetParams(uri="skill://alpha/SKILL.md")))
    assert got["skill"] == ext.entries["skill://alpha/SKILL.md"]
    assert got["resultType"] == "complete"
    with pytest.raises(MCPError) as caught:
        asyncio.run(ext._get(None, GetParams(uri="skill://missing/SKILL.md")))
    assert caught.value.error.code == -32602


def test_links_inside_code_are_ignored(tmp_path: Path) -> None:
    _skill(tmp_path, "alpha", "`[x](nope.md)`\n\n```text\n[y](DESIGN.md)\n```\n[web](https://example.com) [top](#body)\n")
    SkillsExtension(tmp_path)


@pytest.mark.parametrize(
    ("frontmatter", "rule"),
    [
        ("name: alpha\nmetadata:\n  key: value", "flat key: value"),
        ("name: alpha\ntags: [a, b]", "flat key: value"),
        ("name: alpha\ndescription: |", "flat key: value"),
        ('name: alpha\ndescription: "open', "double-quoted"),
        ("name: other", "must equal folder name"),
    ],
)
def test_bad_frontmatter_names_file(tmp_path: Path, frontmatter: str, rule: str) -> None:
    _skill(tmp_path, "alpha", frontmatter=frontmatter)
    with pytest.raises(ValueError, match=rule) as caught:
        SkillsExtension(tmp_path)
    assert str(tmp_path / "alpha" / "SKILL.md") in str(caught.value)


def test_oversize_file_names_file(tmp_path: Path) -> None:
    folder = _skill(tmp_path, "alpha")
    (folder / "big.md").write_bytes(b"x" * (MAX_FILE_BYTES + 1))
    with pytest.raises(ValueError, match="byte limit") as caught:
        SkillsExtension(tmp_path)
    assert str(folder / "big.md") in str(caught.value)


def test_oversize_skill_names_file(tmp_path: Path) -> None:
    folder = _skill(tmp_path, "alpha")
    for index in range(MAX_SKILL_BYTES // MAX_FILE_BYTES + 1):
        (folder / f"part{index}.md").write_bytes(b"x" * MAX_FILE_BYTES)
    with pytest.raises(ValueError, match="skill alpha is over") as caught:
        SkillsExtension(tmp_path)
    assert str(folder) in str(caught.value)


@pytest.mark.parametrize(
    ("body", "rule"),
    [
        ("[x](missing.md)", "names no served file"),
        ("[x](../beta/SKILL.md)", "leaves its skill"),
        ("[x](skill://beta/missing.md)", "names no served file"),
    ],
)
def test_broken_link_names_file(tmp_path: Path, body: str, rule: str) -> None:
    _skill(tmp_path, "alpha", body)
    _skill(tmp_path, "beta")
    with pytest.raises(ValueError, match=rule) as caught:
        SkillsExtension(tmp_path)
    assert str(tmp_path / "alpha" / "SKILL.md") in str(caught.value)
