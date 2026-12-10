"""Tests for in-place TOML edits of Refract config files."""

from __future__ import annotations

from pathlib import Path

import pytest

pytest.importorskip("tomlkit")

from refract.config.edit import (
    ConfigDocument,
    DocumentError,
    EditError,
)
from refract.config.load import load_config_bytes

EXAMPLE = Path(__file__).resolve().parents[1] / "config.v4.toml"

SMALL = """\
# top comment
schema_version = 4

[daemon]
default_profile = "base" # keep me
port = 8765

[[targets]]
id = "a"
backend = "codex"
model = "m"
env = { K = "v" }

[[targets]]
id = "b"
backend = "codex"
model = "m"

[profiles."base"]
worker-implement = ["a"] # list comment
adviser = "a"
code-review = { targets = ["a"], timeout_s = 60 }
general = ["a"]

[profiles.quoted."dotted.key"]
code-review = ["b"]
"""


def doc(text: str = SMALL) -> ConfigDocument:
    return ConfigDocument.parse(text.encode())


def test_example_config_round_trips_byte_for_byte() -> None:
    raw = EXAMPLE.read_bytes()

    assert ConfigDocument.parse(raw).dumps() == raw


@pytest.mark.parametrize(
    ("prefix", "newline"),
    [(b"", b"\n"), (b"\xef\xbb\xbf", b"\n"), (b"", b"\r\n"), (b"\xef\xbb\xbf", b"\r\n")],
    ids=["plain", "bom", "crlf", "bom-crlf"],
)
def test_bom_and_line_endings_survive_an_edit(prefix: bytes, newline: bytes) -> None:
    raw = prefix + SMALL.encode().replace(b"\n", newline)
    document = ConfigDocument.parse(raw)
    assert document.dumps() == raw

    document.add_target({"id": "c", "backend": "codex", "model": "m"})
    out = document.dumps()

    assert out.startswith(prefix)
    assert out.replace(b"\r\n", b"").count(b"\n") == (
        0 if newline == b"\r\n" else out.count(b"\n")
    )


def test_syntax_error_reports_line_and_column() -> None:
    with pytest.raises(DocumentError) as caught:
        ConfigDocument.parse(b"a = 1\nb = [\n")

    assert caught.value.line is not None
    assert caught.value.col is not None


def test_invalid_utf8_is_a_document_error() -> None:
    with pytest.raises(DocumentError):
        ConfigDocument.parse(b"a = '\xff'\n")


def test_target_edit_changes_only_the_edited_value() -> None:
    document = doc()

    document.set_target_value("b", "model", "n")

    assert document.dumps().decode() == SMALL.replace(
        'model = "m"\n\n[profiles', 'model = "n"\n\n[profiles'
    )


def test_target_value_none_removes_the_key() -> None:
    document = doc()

    document.set_target_value("a", "env", None)

    assert "env" not in document.get_target("a")
    assert "K = " not in document.dumps().decode()


def test_inline_env_table_edits_in_place() -> None:
    document = doc()

    document.set_target_value("a", "env", {"K": "w", "L": "x"})

    assert document.get_target("a")["env"] == {"K": "w", "L": "x"}


def test_add_and_delete_target_keep_comments() -> None:
    document = doc()

    document.add_target({"id": "a2", "backend": "codex", "model": "m", "env": {"K": "v"}})
    document.delete_target("b")

    text = document.dumps().decode()
    assert document.target_ids() == ["a", "a2"]
    assert document.get_target("a2")["env"] == {"K": "v"}
    assert "# top comment" in text
    assert "# keep me" in text
    assert "# list comment" in text


def test_duplicate_target_id_is_refused() -> None:
    document = doc()

    with pytest.raises(EditError):
        document.add_target({"id": "b", "backend": "codex", "model": "m"})
    with pytest.raises(EditError):
        document.set_target_value("a", "id", "b")


def test_targets_as_array_of_inline_tables_are_supported() -> None:
    document = doc('targets = [{ id = "a", backend = "codex", model = "m" }]\n')

    document.add_target({"id": "b", "backend": "codex", "model": "m"})
    document.set_target_value("a", "model", "n")
    document.delete_target("b")

    assert document.target_ids() == ["a"]
    assert document.get_target("a")["model"] == "n"


def test_first_target_creates_an_array_of_tables() -> None:
    document = doc("schema_version = 4\n")

    document.add_target({"id": "a", "backend": "codex", "model": "m", "env": {"K": "v"}})

    assert "[[targets]]" in document.dumps().decode()
    assert document.get_target("a")["env"] == {"K": "v"}


@pytest.mark.parametrize(
    ("workflow", "targets", "timeout_s", "expected"),
    [
        ("adviser", ["b"], None, 'adviser = "b"'),
        ("adviser", ["a", "b"], None, 'adviser = ["a", "b"]'),
        ("worker-implement", ["b"], None, 'worker-implement = ["b"] # list comment'),
        ("code-review", ["b"], 90, 'code-review = { targets = ["b"], timeout_s = 90 }'),
        ("code-review", ["b"], None, 'code-review = { targets = ["b"]  }'),
        ("general", ["a"], 30, 'general = {targets = ["a"], timeout_s = 30}'),
    ],
    ids=[
        "string-stays-string",
        "string-grows-to-list",
        "list-in-place",
        "table-in-place",
        "table-drops-timeout",
        "list-becomes-table",
    ],
)
def test_profile_workflow_keeps_its_shape(
    workflow: str, targets: list[str], timeout_s: int | None, expected: str
) -> None:
    document = doc()

    document.set_profile_agent("base", workflow, targets, timeout_s)

    assert expected in document.dumps().decode()


def test_profile_workflow_none_removes_it() -> None:
    document = doc()

    document.set_profile_agent("base", "general", None)

    assert "general" not in document.get_profile("base")


@pytest.mark.parametrize(
    ("agent", "targets", "timeout_s", "reasoning", "expected"),
    [
        ("adviser", ["a"], None, "high", 'adviser = {targets = ["a"], reasoning = "high"}'),
        ("adviser", ["b"], None, "", 'adviser = "b"'),
        ("general", ["a"], None, "medium", 'general = {targets = ["a"], reasoning = "medium"}'),
        (
            "general",
            ["a"],
            30,
            "low",
            'general = {targets = ["a"], timeout_s = 30, reasoning = "low"}',
        ),
        (
            "worker-implement",
            ["b"],
            None,
            "",
            'worker-implement = ["b"] # list comment',
        ),
        (
            "code-review",
            ["b"],
            60,
            "high",
            'code-review = { targets = ["b"], timeout_s = 60, reasoning = "high"}',
        ),
    ],
    ids=[
        "string-becomes-table-with-reasoning",
        "string-empty-reasoning-stays-string",
        "list-becomes-table-with-reasoning",
        "list-becomes-table-with-timeout-and-reasoning",
        "list-empty-reasoning-stays-list",
        "table-adds-reasoning-in-place",
    ],
)
def test_profile_agent_reasoning_sets_and_keeps_toml_shape(
    agent: str,
    targets: list[str],
    timeout_s: int | None,
    reasoning: str | None,
    expected: str,
) -> None:
    document = doc()

    document.set_profile_agent("base", agent, targets, timeout_s, reasoning)

    text = document.dumps().decode()
    assert expected in text
    assert "# keep me" in text


def test_profile_agent_table_keeps_updates_and_removes_reasoning_in_place() -> None:
    source = SMALL.replace(
        'code-review = { targets = ["a"], timeout_s = 60 }',
        'code-review = { targets = ["a"], timeout_s = 60, reasoning = "high" }',
    )
    document = doc(source)

    document.set_profile_agent("base", "code-review", ["b"], 60, "high")
    assert document.get_profile("base")["code-review"] == {
        "targets": ["b"],
        "timeout_s": 60,
        "reasoning": "high",
    }
    assert 'code-review = { targets = ["b"], timeout_s = 60, reasoning = "high" }' in document.dumps().decode()

    document.set_profile_agent("base", "code-review", ["b"], 60, "low")
    assert document.get_profile("base")["code-review"]["reasoning"] == "low"

    document.set_profile_agent("base", "code-review", ["b"], 60, None)
    assert document.get_profile("base")["code-review"] == {"targets": ["b"], "timeout_s": 60}
    assert "reasoning" not in document.dumps().decode()

    document.set_profile_agent("base", "code-review", ["b"], 60, "high")
    document.set_profile_agent("base", "code-review", ["b"], 60, "")
    assert document.get_profile("base")["code-review"] == {"targets": ["b"], "timeout_s": 60}
    assert "reasoning" not in document.dumps().decode()
    assert "# list comment" in document.dumps().decode()


@pytest.mark.parametrize(
    ("agent", "targets", "timeout_s", "reasoning", "strategy", "expected"),
    [
        (
            "adviser",
            ["a"],
            None,
            None,
            "round-robin",
            'adviser = {targets = ["a"], strategy = "round-robin"}',
        ),
        ("adviser", ["b"], None, None, None, 'adviser = "b"'),
        (
            "general",
            ["a"],
            None,
            None,
            "round-robin",
            'general = {targets = ["a"], strategy = "round-robin"}',
        ),
        (
            "general",
            ["a"],
            30,
            "low",
            "round-robin",
            'general = {targets = ["a"], timeout_s = 30, reasoning = "low", strategy = "round-robin"}',
        ),
        (
            "worker-implement",
            ["b"],
            None,
            None,
            None,
            'worker-implement = ["b"] # list comment',
        ),
        (
            "code-review",
            ["b"],
            60,
            None,
            "round-robin",
            'code-review = { targets = ["b"], timeout_s = 60, strategy = "round-robin"}',
        ),
    ],
    ids=[
        "string-becomes-table-with-strategy",
        "string-none-strategy-stays-string",
        "list-becomes-table-with-strategy",
        "list-becomes-table-with-all-keys",
        "list-none-strategy-stays-list",
        "table-adds-strategy-in-place",
    ],
)
def test_profile_agent_strategy_sets_and_keeps_toml_shape(
    agent: str,
    targets: list[str],
    timeout_s: int | None,
    reasoning: str | None,
    strategy: str | None,
    expected: str,
) -> None:
    document = doc()

    document.set_profile_agent("base", agent, targets, timeout_s, reasoning, strategy)

    text = document.dumps().decode()
    assert expected in text
    assert "# keep me" in text


def test_profile_agent_table_keeps_updates_and_removes_strategy_in_place() -> None:
    source = SMALL.replace(
        'code-review = { targets = ["a"], timeout_s = 60 }',
        'code-review = { targets = ["a"], timeout_s = 60, strategy = "round-robin" }',
    )
    document = doc(source)

    document.set_profile_agent("base", "code-review", ["b"], 60, None, "round-robin")
    assert document.get_profile("base")["code-review"] == {
        "targets": ["b"],
        "timeout_s": 60,
        "strategy": "round-robin",
    }
    assert (
        'code-review = { targets = ["b"], timeout_s = 60, strategy = "round-robin" }'
        in document.dumps().decode()
    )

    document.set_profile_agent("base", "code-review", ["b"], 60, None, "quota-first")
    assert document.get_profile("base")["code-review"]["strategy"] == "quota-first"

    document.set_profile_agent("base", "code-review", ["b"], 60, None, None)
    assert document.get_profile("base")["code-review"] == {"targets": ["b"], "timeout_s": 60}
    assert "strategy" not in document.dumps().decode()
    assert "# list comment" in document.dumps().decode()


def test_profile_agent_table_adds_changes_and_removes_inline_weights() -> None:
    entry = 'code-review = { targets = ["a"], timeout_s = 60 }'
    document = doc(SMALL.replace(entry, f"{entry} # table comment"))
    targets = ["a", "codex/terra-high"]

    document.set_profile_agent(
        "base", "code-review", targets, 60, strategy="weighted", weights={"a": 1},
    )
    assert "weights = {a = 1}" in document.dumps().decode()
    assert "# table comment" in document.dumps().decode()

    weights = {"codex/terra-high": 3}
    document.set_profile_agent(
        "base", "code-review", targets, 60, strategy="weighted", weights=weights,
    )
    assert 'weights = {"codex/terra-high" = 3}' in document.dumps().decode()
    assert document.get_profile("base")["code-review"]["weights"] == weights
    assert "# table comment" in document.dumps().decode()

    document.set_profile_agent("base", "code-review", targets, 60, strategy="weighted")
    assert document.get_profile("base")["code-review"] == {
        "targets": targets,
        "timeout_s": 60,
        "strategy": "weighted",
    }
    assert "weights" not in document.dumps().decode()
    assert "# table comment" in document.dumps().decode()


def test_profile_agent_list_promotes_to_table_with_weights_and_keeps_comment() -> None:
    document = doc()

    document.set_profile_agent("base", "worker-implement", ["a"], weights={"a": 3})

    assert 'worker-implement = {targets = ["a"], weights = {a = 3}} # list comment' in (
        document.dumps().decode()
    )


def test_quoted_and_dotted_profile_keys_are_listed_and_kept() -> None:
    document = doc()

    assert document.profile_ids() == ["base", "quoted"]
    document.add_profile("copy", document.get_profile("base"))
    document.delete_profile("copy")

    assert document.dumps().decode() == SMALL


def test_add_profile_with_extends_is_valid_config() -> None:
    document = ConfigDocument.parse(EXAMPLE.read_bytes())

    document.add_profile("mine")
    document.set_profile_extends("mine", "base")
    document.set_profile_agent("mine", "code-review", ["codex/sol-high"])

    config = load_config_bytes(document.dumps(), EXAMPLE)
    assert "mine" in config.profiles


def test_references_find_profiles_and_default_profile() -> None:
    document = doc()

    document.add_profile("child", {"extends": "base"})

    assert document.target_references("a") == [
        "profiles.base.worker-implement",
        "profiles.base.adviser",
        "profiles.base.code-review",
        "profiles.base.general",
    ]
    assert document.profile_references("base") == [
        "profiles.child.extends",
        "daemon.default_profile",
    ]


def test_dynamic_agent_keys_round_trip_and_validate() -> None:
    document = doc(
        """schema_version = 4

[daemon]
default_profile = "base"

[[targets]]
id = "a"
backend = "codex"
model = "m"

[profiles.base]
worker-implement = "a"
"""
    )

    document.set_profile_agent("base", "custom-agent", ["a"])

    assert "profiles.base.custom-agent" in document.target_references("a")
    assert 'custom-agent = ["a"]' in document.dumps().decode()
    with pytest.raises(EditError, match="agent"):
        document.set_profile_agent("base", "BadAgent", ["a"])


def test_agent_references_find_each_profile_key_that_names_the_agent() -> None:
    document = doc()

    document.add_profile("child", {"extends": "base", "code-review": "b"})

    assert document.agent_references("code-review") == ["profiles.base.code-review", "profiles.child.code-review"]
    assert document.agent_references("general") == ["profiles.base.general"]
    assert document.agent_references("missing") == []


def test_profile_extends_none_removes_the_parent_and_keeps_comments() -> None:
    document = doc()
    document.add_profile("child", {"extends": "base", "adviser": "b"})

    document.set_profile_extends("child", None)

    assert "extends" not in document.get_profile("child")
    assert document.get_profile("child") == {"adviser": "b"}
    assert "# keep me" in document.dumps().decode()


def test_target_env_and_optional_keys_set_and_remove_without_touching_other_lines() -> None:
    document = doc()

    document.set_target_value("b", "env", {"TOKEN": "replace-me"})
    document.set_target_value("b", "model", None)
    document.set_target_value("a", "env", None)

    config = load_config_bytes(document.dumps(), EXAMPLE)
    assert {target.id: dict(target.env) for target in config.targets} == {"a": {}, "b": {"TOKEN": "replace-me"}}
    assert config.targets[1].model == ""
    assert "# keep me" in document.dumps().decode()
    assert "# list comment" in document.dumps().decode()


def test_config_edit_and_write_export_only_active_api() -> None:
    from refract.config import edit, write

    assert set(edit.__all__) == {"ConfigDocument", "DocumentError", "EditError"}
    assert set(write.__all__) == {
        "CommitError",
        "commit",
        "commit_global",
        "commit_project",
        "create_file",
        "locked",
        "project_config_path",
        "replace_file",
        "revision",
    }
