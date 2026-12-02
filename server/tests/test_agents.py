"""Tests for agent and rule loading, rendering, and starter seeding."""

from __future__ import annotations

from pathlib import Path

import pytest

from refract.agents import (
    NAME_PATTERN,
    AgentDefinition,
    AgentRenderError,
    RuleDefinition,
    load_catalog,
    render_agent,
    seed_starter_files,
)


def _write(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


def test_load_catalog_valid_agent_and_rules_variants(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(home / "rules" / "testing.md", "Write tests first.\n")
    _write(home / "rules" / "style.md", "Keep functions short.\n")

    _write(
        home / "agents" / "all-rules.md",
        "---\nname: all-rules\ndescription: Uses all rules\n---\n\nDo the work.\n",
    )
    _write(
        home / "agents" / "no-rules.md",
        "---\nname: no-rules\ndescription: Uses no rules\nrules: []\n---\n\nJust the body.\n",
    )
    _write(
        home / "agents" / "inline-rules.md",
        "---\nname: inline-rules\ndescription: Inline\nrules: [style, testing]\n---\n\nBody A.\n",
    )
    _write(
        home / "agents" / "block-rules.md",
        (
            '---\nname: block-rules\ndescription: "Quoted description"\n'
            "rules:\n  - testing\n---\n\nBody B.\n"
        ),
    )

    catalog = load_catalog(home)
    assert catalog.issues == ()
    assert set(catalog.agents) == {
        "all-rules",
        "no-rules",
        "inline-rules",
        "block-rules",
    }
    assert catalog.agents["all-rules"].rules is None
    assert catalog.agents["all-rules"].source == "global"
    assert catalog.agents["all-rules"].description == "Uses all rules"
    assert catalog.agents["all-rules"].body == "Do the work."

    assert catalog.agents["no-rules"].rules == ()
    assert catalog.agents["inline-rules"].rules == ("style", "testing")
    assert catalog.agents["block-rules"].rules == ("testing",)
    assert catalog.agents["block-rules"].description == "Quoted description"


def test_load_catalog_project_override_replaces_global(tmp_path: Path) -> None:
    home = tmp_path / "home"
    repo = tmp_path / "repo"

    _write(home / "rules" / "testing.md", "Global testing.\n")
    _write(repo / ".refract" / "rules" / "testing.md", "Project testing.\n")
    _write(repo / ".refract" / "rules" / "local.md", "Project local.\n")

    _write(
        home / "agents" / "worker.md",
        "---\nname: worker\ndescription: Global worker\n---\n\nGlobal body.\n",
    )
    _write(
        repo / ".refract" / "agents" / "worker.md",
        "---\nname: worker\ndescription: Project worker\nrules: [local]\n---\n\nProject body.\n",
    )

    catalog = load_catalog(home, repo)
    assert catalog.issues == ()
    assert catalog.rules["testing"].source == "project"
    assert catalog.rules["testing"].body == "Project testing."
    assert catalog.rules["local"].source == "project"

    worker = catalog.agents["worker"]
    assert worker.source == "project"
    assert worker.description == "Project worker"
    assert worker.rules == ("local",)
    assert worker.body == "Project body."


def test_load_catalog_ignores_non_md_files(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(home / "agents" / "notes.txt", "Not an agent")
    _write(home / "agents" / ".DS_Store", "junk")
    _write(home / "rules" / "ignore.yaml", "a: b")
    (home / "agents" / "subdir").mkdir(parents=True)

    catalog = load_catalog(home)
    assert catalog.agents == {}
    assert catalog.rules == {}
    assert catalog.issues == ()


def test_load_catalog_strips_rule_frontmatter(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(
        home / "rules" / "testing.md",
        "---\ntitle: Testing\n---\n\nAlways run tests.\n",
    )
    _write(
        home / "rules" / "plain.md",
        "Plain markdown rule.\n",
    )

    catalog = load_catalog(home)
    assert catalog.issues == ()
    assert catalog.rules["testing"].body == "Always run tests."
    assert catalog.rules["plain"].body == "Plain markdown rule."


@pytest.mark.parametrize(
    ("filename", "content", "expected_loc_tail"),
    [
        (
            "bad_name.md",
            "---\nname: bad_name\ndescription: Underscore\n---\n\nBody.\n",
            "name",
        ),
        (
            "Upper.md",
            "---\nname: Upper\ndescription: Uppercase\n---\n\nBody.\n",
            "name",
        ),
        (
            "-leading.md",
            "---\nname: -leading\ndescription: Leading dash\n---\n\nBody.\n",
            "name",
        ),
        (
            f"{'a' * 65}.md",
            f"---\nname: {'a' * 65}\ndescription: Too long\n---\n\nBody.\n",
            "name",
        ),
        (
            "mismatch.md",
            "---\nname: other\ndescription: Mismatch\n---\n\nBody.\n",
            "name",
        ),
        (
            "no-frontmatter.md",
            "Just markdown without frontmatter.\n",
            "frontmatter",
        ),
        (
            "missing-desc.md",
            "---\nname: missing-desc\n---\n\nBody.\n",
            "description",
        ),
        (
            "unknown-rule.md",
            "---\nname: unknown-rule\ndescription: Bad rule\nrules: [missing]\n---\n\nBody.\n",
            "missing",
        ),
        (
            "extra-key.md",
            "---\nname: extra-key\ndescription: Extra\nmodel: sonnet\n---\n\nBody.\n",
            "model",
        ),
    ],
    ids=[
        "underscore-name",
        "uppercase-name",
        "leading-dash-name",
        "overlong-name",
        "stem-mismatch",
        "missing-frontmatter",
        "missing-description",
        "unknown-rule",
        "extra-frontmatter-key",
    ],
)
def test_load_catalog_rejects_invalid_agent_files(
    tmp_path: Path,
    filename: str,
    content: str,
    expected_loc_tail: str,
) -> None:
    home = tmp_path / "home"
    agent_path = _write(home / "agents" / filename, content)

    catalog = load_catalog(home)
    assert catalog.agents == {}
    assert len(catalog.issues) == 1
    issue = catalog.issues[0]
    assert issue.path == agent_path
    assert issue.code == "config_invalid"
    assert expected_loc_tail in issue.loc


def test_render_agent_uses_explicit_rule_order_and_headings(tmp_path: Path) -> None:
    rules = {
        "alpha": RuleDefinition(
            name="alpha",
            source="global",
            body="Alpha rule.",
            path=tmp_path / "alpha.md",
        ),
        "beta": RuleDefinition(
            name="beta",
            source="global",
            body="Beta rule.",
            path=tmp_path / "beta.md",
        ),
    }
    agent = AgentDefinition(
        name="worker",
        description="Worker",
        source="global",
        rules=("beta", "alpha"),
        body="Agent instructions.",
        path=tmp_path / "worker.md",
    )

    rendered = render_agent(agent, rules)
    assert rendered == (
        "Agent instructions.\n\n"
        "## Rule: beta\n\n"
        "Beta rule.\n\n"
        "## Rule: alpha\n\n"
        "Alpha rule."
    )


def test_render_agent_absent_rules_renders_all_in_name_order(tmp_path: Path) -> None:
    rules = {
        "zeta": RuleDefinition(
            name="zeta", source="global", body="Z.", path=tmp_path / "z.md"
        ),
        "alpha": RuleDefinition(
            name="alpha", source="global", body="A.", path=tmp_path / "a.md"
        ),
    }
    agent = AgentDefinition(
        name="worker",
        description="Worker",
        source="global",
        rules=None,
        body="Body.",
        path=tmp_path / "worker.md",
    )

    rendered = render_agent(agent, rules)
    assert rendered == "Body.\n\n## Rule: alpha\n\nA.\n\n## Rule: zeta\n\nZ."


def test_render_agent_empty_rules_renders_body_only(tmp_path: Path) -> None:
    rules = {
        "alpha": RuleDefinition(
            name="alpha", source="global", body="A.", path=tmp_path / "a.md"
        ),
    }
    agent = AgentDefinition(
        name="worker",
        description="Worker",
        source="global",
        rules=(),
        body="Body only.",
        path=tmp_path / "worker.md",
    )

    assert render_agent(agent, rules) == "Body only."


def test_render_agent_rejects_unknown_rule(tmp_path: Path) -> None:
    agent = AgentDefinition(
        name="worker",
        description="Worker",
        source="global",
        rules=("missing",),
        body="Body.",
        path=tmp_path / "worker.md",
    )

    with pytest.raises(AgentRenderError) as exc_info:
        render_agent(agent, {})
    assert exc_info.value.code == "config_invalid"


def test_render_agent_enforces_24000_utf8_byte_limit(tmp_path: Path) -> None:
    exact_agent = AgentDefinition(
        name="exact",
        description="Exact",
        source="global",
        rules=(),
        body="a" * 24_000,
        path=tmp_path / "exact.md",
    )
    assert len(render_agent(exact_agent, {}).encode("utf-8")) == 24_000

    # Multi-byte UTF-8 characters can exceed 24,000 bytes even when len(str) <= 24,000.
    oversized_agent = AgentDefinition(
        name="oversized",
        description="Oversized",
        source="global",
        rules=(),
        body="\u00e9" * 12_001,
        path=tmp_path / "oversized.md",
    )
    with pytest.raises(AgentRenderError) as exc_info:
        render_agent(oversized_agent, {})
    assert exc_info.value.code == "config_invalid"


def test_seed_starter_files_populates_missing_directories(tmp_path: Path) -> None:
    home = tmp_path / "home"
    seed_starter_files(home)

    agents_dir = home / "agents"
    rules_dir = home / "rules"
    assert sorted(p.name for p in agents_dir.iterdir()) == [
        "adviser.md",
        "code-review.md",
        "general.md",
        "worker-implement.md",
    ]
    assert sorted(p.name for p in rules_dir.iterdir()) == [
        "coding-style.md",
        "security.md",
        "testing.md",
    ]


def test_seed_starter_files_leaves_existing_edited_and_deleted_files(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    seed_starter_files(home)

    edited = home / "agents" / "general.md"
    edited.write_text("Custom content.\n", encoding="utf-8")
    deleted = home / "agents" / "adviser.md"
    deleted.unlink()
    extra = home / "rules" / "custom.md"
    extra.write_text("Custom rule.\n", encoding="utf-8")

    seed_starter_files(home)

    assert edited.read_text(encoding="utf-8") == "Custom content.\n"
    assert not deleted.exists()
    assert extra.read_text(encoding="utf-8") == "Custom rule.\n"

    # Existing empty directory is also left untouched.
    empty_home = tmp_path / "empty_home"
    (empty_home / "agents").mkdir(parents=True)
    seed_starter_files(empty_home)
    assert list((empty_home / "agents").iterdir()) == []
    assert (empty_home / "rules").is_dir()


def test_seed_starter_files_logs_warning_on_write_failure(
    tmp_path: Path,
    caplog: pytest.LogCaptureFixture,
) -> None:
    blocked_home = tmp_path / "blocked"
    blocked_home.write_text("file blocking mkdir", encoding="utf-8")

    with caplog.at_level("WARNING", logger="refract.agents"):
        seed_starter_files(blocked_home)

    assert any(record.levelname == "WARNING" for record in caplog.records)


def test_starter_files_load_cleanly_and_render_below_limit(tmp_path: Path) -> None:
    home = tmp_path / "home"
    seed_starter_files(home)

    for folder in ("agents", "rules"):
        for file_path in (home / folder).iterdir():
            assert len(file_path.read_bytes()) < 4_000

    catalog = load_catalog(home)
    assert catalog.issues == ()
    assert set(catalog.agents) == {
        "adviser",
        "code-review",
        "general",
        "worker-implement",
    }
    assert set(catalog.rules) == {"coding-style", "security", "testing"}

    for agent in catalog.agents.values():
        rendered = render_agent(agent, catalog.rules)
        assert rendered
        assert len(rendered.encode("utf-8")) <= 24_000


def test_load_catalog_reads_utf8_bom_agent_file(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(
        home / "agents" / "bom-agent.md",
        "\ufeff---\nname: bom-agent\ndescription: BOM agent\nrules: []\n---\n\nBody.\n",
    )

    catalog = load_catalog(home)
    assert catalog.issues == ()
    assert "bom-agent" in catalog.agents
    assert catalog.agents["bom-agent"].body == "Body."


def test_load_catalog_unsupported_yaml_form_names_supported_subset(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    _write(
        home / "agents" / "folded.md",
        "---\nname: folded\ndescription: >\n  Folded text.\n---\n\nBody.\n",
    )

    catalog = load_catalog(home)
    assert catalog.agents == {}
    assert len(catalog.issues) == 1
    msg = catalog.issues[0].msg
    assert "key: value" in msg
    assert "[a, b]" in msg
    assert "- a" in msg


def test_load_catalog_rejects_duplicate_rule_names(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(home / "rules" / "testing.md", "Write tests.\n")
    _write(
        home / "agents" / "dup-rules.md",
        "---\nname: dup-rules\ndescription: Dup\nrules: [testing, testing]\n---\n\nBody.\n",
    )

    catalog = load_catalog(home)
    assert catalog.agents == {}
    assert len(catalog.issues) == 1
    assert "rules" in catalog.issues[0].loc


def test_name_pattern_rejects_trailing_newline() -> None:
    assert NAME_PATTERN.fullmatch("valid-name") is not None
    assert NAME_PATTERN.fullmatch("valid-name\n") is None


def test_invalid_rule_file_invalidates_agents_that_use_it(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(home / "rules" / "testing.md", "Write tests.\n")
    _write(home / "rules" / "broken.md", "---\nname: broken\n")
    _write(home / "agents" / "all-rules.md", "---\nname: all-rules\ndescription: All\n---\n\nBody.\n")
    _write(home / "agents" / "picks-broken.md", "---\nname: picks-broken\ndescription: Broken\nrules: [broken]\n---\n\nBody.\n")
    _write(home / "agents" / "picks-valid.md", "---\nname: picks-valid\ndescription: Valid\nrules: [testing]\n---\n\nBody.\n")

    catalog = load_catalog(home)

    assert set(catalog.agents) == {"picks-valid"}
    by_agent = {issue.path.stem: issue for issue in catalog.issues if issue.path.parent.name == "agents"}
    assert set(by_agent) == {"all-rules", "picks-broken"}
    for issue in by_agent.values():
        assert issue.loc[1:] == ("rules", "broken")
        assert "broken.md is invalid" in issue.msg


def test_load_catalog_reads_a_fallback_agent_name(tmp_path: Path) -> None:
    home = tmp_path / "home"
    _write(home / "agents" / "frontend.md", "---\nname: frontend\ndescription: UI work.\nfallback: worker-implement\n---\n\nBody.\n")
    _write(home / "agents" / "plain.md", "---\nname: plain\ndescription: No fallback.\n---\n\nBody.\n")

    catalog = load_catalog(home)

    assert catalog.issues == ()
    assert catalog.agents["frontend"].fallback == "worker-implement"
    assert catalog.agents["plain"].fallback is None


@pytest.mark.parametrize(
    "fallback",
    ["frontend", "Bad_Name", "implement", '""', "a" * 65],
    ids=["self", "invalid-name", "removed-workflow-name", "empty", "too-long"],
)
def test_load_catalog_rejects_an_invalid_fallback(tmp_path: Path, fallback: str) -> None:
    home = tmp_path / "home"
    path = _write(
        home / "agents" / "frontend.md",
        f"---\nname: frontend\ndescription: UI work.\nfallback: {fallback}\n---\n\nBody.\n",
    )

    catalog = load_catalog(home)

    assert catalog.agents == {}
    assert [(issue.path, issue.loc[1:]) for issue in catalog.issues] == [(path, ("fallback",))]
