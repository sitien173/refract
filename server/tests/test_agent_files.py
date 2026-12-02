"""Tests for agent file writes, deletes, and the body_path reader."""

from __future__ import annotations

import os
import stat
import tempfile
from pathlib import Path

import pytest

from refract.agent_files import (
    MAX_BODY_BYTES,
    AgentFileError,
    agents_directory,
    current_agent,
    delete_agent,
    fallback_references,
    read_body_path,
    write_agent,
)
from refract.agents import load_catalog


@pytest.fixture
def home(tmp_path: Path) -> Path:
    path = tmp_path / "home"
    (path / "rules").mkdir(parents=True)
    (path / "rules" / "testing.md").write_text("Write tests first.\n", encoding="utf-8")
    return path


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    path = tmp_path / "repo"
    path.mkdir()
    return path


def _add(home: Path, project_root: Path | None = None, name: str = "frontend", **changes: object) -> Path:
    values: dict[str, object] = {
        "name": name, "description": "UI work.", "body": "Build the UI.", "rules": None, "fallback": None,
        "create": True, **changes,
    }
    return write_agent(home, project_root, **values)  # type: ignore[arg-type]


def _error(call) -> AgentFileError:
    with pytest.raises(AgentFileError) as caught:
        call()
    return caught.value


def test_write_agent_writes_a_file_that_load_catalog_accepts(home: Path) -> None:
    path = _add(home, rules=["testing"], fallback="worker-implement", body="Line one.\r\n\r\nLine two.")

    catalog = load_catalog(home)
    agent = catalog.agents["frontend"]
    assert catalog.issues == ()
    assert path == (home / "agents" / "frontend.md").resolve()
    assert (agent.description, agent.rules, agent.fallback) == ("UI work.", ("testing",), "worker-implement")
    assert agent.body == "Line one.\n\nLine two."


def test_write_agent_without_rules_or_fallback_keeps_the_defaults(home: Path) -> None:
    _add(home)

    agent = load_catalog(home).agents["frontend"]

    assert (agent.rules, agent.fallback) == (None, None)


def test_write_agent_with_an_empty_rules_list_keeps_it_empty(home: Path) -> None:
    _add(home, rules=[])

    assert load_catalog(home).agents["frontend"].rules == ()


def test_add_refuses_an_existing_file_and_edit_refuses_a_missing_one(home: Path) -> None:
    _add(home)

    assert _error(lambda: _add(home)).code == "already_exists"
    assert _error(lambda: _add(home, name="ghost", create=False)).code == "not_found"
    assert not (home / "agents" / "ghost.md").exists()


def test_edit_replaces_the_text_and_keeps_the_file_mode(home: Path) -> None:
    path = _add(home)
    if os.name != "nt":
        path.chmod(0o640)

    _add(home, create=False, description="New description.", body="New body.")

    assert load_catalog(home).agents["frontend"].description == "New description."
    assert load_catalog(home).agents["frontend"].body == "New body."
    if os.name != "nt":
        assert stat.S_IMODE(path.stat().st_mode) == 0o640
    assert [item.name for item in path.parent.iterdir() if item.name.endswith(".tmp")] == []


@pytest.mark.parametrize(
    ("changes", "loc"),
    [
        ({"description": ""}, "description"),
        ({"description": "Line one.\nLine two."}, "description"),
        ({"description": "'quoted'"}, "frontmatter"),
        ({"rules": ["missing"]}, "rules.missing"),
        ({"fallback": "frontend"}, "fallback"),
        ({"fallback": "Bad_Name"}, "fallback"),
        ({"body": "x" * 24_001, "rules": []}, "body"),
    ],
    ids=["empty-description", "multiline-description", "quoted-description", "unknown-rule", "self-fallback",
         "bad-fallback", "too-long"],
)
def test_invalid_agent_text_is_refused_and_nothing_is_written(home: Path, changes: dict, loc: str) -> None:
    error = _error(lambda: _add(home, **changes))

    assert (error.code, error.loc) == ("invalid", loc)
    assert not (home / "agents" / "frontend.md").exists()


def test_body_at_the_render_limit_is_accepted(home: Path) -> None:
    _add(home, body="x" * 24_000, rules=[])

    assert len(load_catalog(home).agents["frontend"].body) == 24_000


def test_edit_that_makes_the_file_invalid_keeps_the_old_bytes(home: Path) -> None:
    path = _add(home)
    before = path.read_bytes()

    error = _error(lambda: _add(home, create=False, rules=["missing"]))

    assert error.code == "invalid"
    assert path.read_bytes() == before


@pytest.mark.parametrize("name", ["../x", "a/b", "A", "x.md", "", "implement", "a" * 65, "x\n"])
def test_name_that_could_change_the_path_is_refused(home: Path, tmp_path: Path, name: str) -> None:
    assert _error(lambda: _add(home, name=name)).code == "invalid"
    assert _error(lambda: delete_agent(home, None, name)).code == "invalid"
    assert sorted(path.name for path in tmp_path.rglob("*.md")) == ["testing.md"]


def test_project_scope_writes_under_the_project_directory_only(home: Path, repo: Path) -> None:
    path = _add(home, repo)

    assert path == (repo / ".refract" / "agents" / "frontend.md").resolve()
    assert not (home / "agents").exists()
    assert load_catalog(home, repo).agents["frontend"].source == "project"


def test_project_agent_may_use_a_global_rule(home: Path, repo: Path) -> None:
    _add(home, repo, rules=["testing"])

    assert load_catalog(home, repo).agents["frontend"].rules == ("testing",)


def test_global_agent_cannot_use_a_project_only_rule(home: Path, repo: Path) -> None:
    (repo / ".refract" / "rules").mkdir(parents=True)
    (repo / ".refract" / "rules" / "local.md").write_text("Local.\n", encoding="utf-8")

    assert _error(lambda: _add(home, rules=["local"])).loc == "rules.local"


def test_current_agent_returns_only_an_agent_with_a_file_in_the_scope(home: Path, repo: Path) -> None:
    _add(home)

    assert current_agent(home, None, "frontend") is not None
    assert current_agent(home, repo, "frontend") is None
    assert current_agent(home, None, "ghost") is None


def test_delete_removes_the_file(home: Path) -> None:
    path = _add(home)

    delete_agent(home, None, "frontend")

    assert not path.exists()


def test_delete_of_a_missing_agent_is_not_found(home: Path) -> None:
    assert _error(lambda: delete_agent(home, None, "ghost")).code == "not_found"
    _add(home)
    assert _error(lambda: delete_agent(home, None, "ghost")).code == "not_found"


def test_delete_is_refused_while_a_profile_key_names_the_agent(home: Path) -> None:
    path = _add(home)

    error = _error(lambda: delete_agent(home, None, "frontend", ["profiles.base.frontend"]))

    assert (error.code, error.references) == ("in_use", ("profiles.base.frontend",))
    assert path.exists()


def test_delete_is_refused_while_another_agent_names_it_as_fallback(home: Path) -> None:
    _add(home, name="backup", fallback="frontend")
    path = _add(home)

    error = _error(lambda: delete_agent(home, None, "frontend"))

    assert (error.code, error.references) == ("in_use", ("agents.backup.fallback",))
    assert fallback_references(home, None, "frontend") == ["agents.backup.fallback"]
    assert path.exists()
    delete_agent(home, None, "backup")
    delete_agent(home, None, "frontend")
    assert not path.exists()


def test_writes_leave_only_the_agent_files_and_one_lock_file(home: Path) -> None:
    _add(home)
    _add(home, name="backup")
    delete_agent(home, None, "backup")

    assert sorted(item.name for item in agents_directory(home, None).iterdir()) == [".write.lock", "frontend.md"]


def test_project_writes_put_no_lock_file_in_the_checkout(home: Path, repo: Path) -> None:
    _add(home, repo)
    _add(home, repo, name="backup")
    delete_agent(home, repo, "backup")

    assert sorted(item.name for item in agents_directory(home, repo).iterdir()) == ["frontend.md"]
    assert [item.name for item in (repo / ".refract").iterdir()] == ["agents"]
    assert any(item.name.startswith("agents-") for item in (home / "locks").iterdir())


def _link(link: Path, target: Path) -> None:
    try:
        link.symlink_to(target, target_is_directory=target.is_dir())
    except (OSError, NotImplementedError):
        pytest.skip("this process cannot create a symbolic link")


@pytest.mark.parametrize("action", ["add", "delete"])
def test_project_agents_directory_link_outside_the_checkout_is_refused(
    home: Path, repo: Path, tmp_path: Path, action: str
) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "frontend.md").write_text("keep\n", encoding="utf-8")
    (repo / ".refract").mkdir()
    _link(repo / ".refract" / "agents", outside)

    call = (lambda: _add(home, repo, name="backup")) if action == "add" else (lambda: delete_agent(home, repo, "frontend"))
    error = _error(call)

    assert (error.code, error.loc) == ("invalid", "path")
    assert sorted(item.name for item in outside.iterdir()) == ["frontend.md"]
    assert (outside / "frontend.md").read_text(encoding="utf-8") == "keep\n"


def test_project_refract_directory_link_outside_the_checkout_is_refused(home: Path, repo: Path, tmp_path: Path) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    _link(repo / ".refract", outside)

    error = _error(lambda: _add(home, repo))

    assert error.code == "invalid"
    assert list(outside.iterdir()) == []


def test_project_agent_file_link_is_refused_and_the_target_is_unchanged(home: Path, repo: Path, tmp_path: Path) -> None:
    secret = tmp_path / "secret.md"
    secret.write_text("secret\n", encoding="utf-8")
    directory = agents_directory(home, repo)
    directory.mkdir(parents=True)
    _link(directory / "frontend.md", secret)

    error = _error(lambda: _add(home, repo, create=False))

    assert error.code == "invalid"
    assert secret.read_text(encoding="utf-8") == "secret\n"


# body_path


@pytest.fixture
def temp_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    path = tmp_path / "tmp"
    path.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(path))
    return path


def test_body_path_reads_a_utf8_file_in_the_temp_directory(temp_dir: Path) -> None:
    (temp_dir / "body.md").write_text("Body text. \u00e9\n", encoding="utf-8")

    assert read_body_path(str(temp_dir / "body.md")) == "Body text. \u00e9\n"


def test_body_path_accepts_exactly_the_byte_limit(temp_dir: Path) -> None:
    (temp_dir / "body.md").write_bytes(b"x" * MAX_BODY_BYTES)

    assert len(read_body_path(str(temp_dir / "body.md"))) == MAX_BODY_BYTES


@pytest.mark.parametrize("kind", ["relative", "outside", "traversal", "missing", "directory", "non-utf8", "too-large"])
def test_body_path_rejects_each_bad_case(tmp_path: Path, temp_dir: Path, kind: str) -> None:
    outside = tmp_path / "outside.md"
    outside.write_text("secret\n", encoding="utf-8")
    (temp_dir / "folder").mkdir()
    (temp_dir / "bad.md").write_bytes(b"\xff\xfe\x00bad")
    (temp_dir / "big.md").write_bytes(b"x" * (MAX_BODY_BYTES + 1))
    value = {
        "relative": "body.md",
        "outside": str(outside),
        "traversal": str(temp_dir / ".." / "outside.md"),
        "missing": str(temp_dir / "nothing.md"),
        "directory": str(temp_dir / "folder"),
        "non-utf8": str(temp_dir / "bad.md"),
        "too-large": str(temp_dir / "big.md"),
    }[kind]

    error = _error(lambda: read_body_path(value))

    assert (error.code, error.loc) == ("invalid", "body_path")
    assert "secret" not in str(error)


def test_body_path_rejects_a_symbolic_link(tmp_path: Path, temp_dir: Path) -> None:
    (temp_dir / "real.md").write_text("Body.\n", encoding="utf-8")
    link = temp_dir / "link.md"
    try:
        link.symlink_to(temp_dir / "real.md")
    except (OSError, NotImplementedError):
        pytest.skip("this process cannot create a symbolic link")

    assert "symbolic link" in str(_error(lambda: read_body_path(str(link))))


def test_body_path_rejects_a_link_that_points_outside_the_temp_directory(tmp_path: Path, temp_dir: Path) -> None:
    (tmp_path / "secret.md").write_text("secret\n", encoding="utf-8")
    link = temp_dir / "link.md"
    try:
        link.symlink_to(tmp_path / "secret.md")
    except (OSError, NotImplementedError):
        pytest.skip("this process cannot create a symbolic link")

    assert _error(lambda: read_body_path(str(link))).code == "invalid"
