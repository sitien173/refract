"""Tests for validating and committing config files."""

from __future__ import annotations

import os
import stat
import subprocess
import sys
from pathlib import Path

import pytest

from refract.config import write
from refract.config.load import load_config, load_project_config
from refract.config.write import CommitError, commit_global, commit_project, revision

GLOBAL = """\
# Global config
schema_version = 4

[daemon]
default_profile = "base"

[[targets]]
id = "a"
backend = "codex"
model = "m"

[[targets]]
id = "b"
backend = "codex"
model = "m"

[profiles.base]
worker-implement = ["a"]
adviser = ["a"]
code-review = ["a"]
general = ["a"]
"""

WITHOUT_B = GLOBAL.replace('[[targets]]\nid = "b"\nbackend = "codex"\nmodel = "m"\n\n', "")

PROJECT = """\
[profiles.base]
worker-implement = ["b"]
"""


@pytest.fixture
def global_path() -> Path:
    path = Path(os.environ["REFRACT_HOME"]) / "config.toml"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(GLOBAL.encode())
    return path


def make_project(root: Path, text: str = PROJECT) -> Path:
    path = write.project_config_path(root)
    path.parent.mkdir(parents=True)
    path.write_bytes(text.encode())
    return path


def leftovers(directory: Path) -> list[str]:
    return sorted(path.name for path in directory.iterdir() if path.name.endswith(".tmp"))


def test_commit_global_replaces_valid_bytes_and_keeps_a_backup(global_path: Path) -> None:
    data = GLOBAL.replace('model = "m"', 'model = "n"', 1).encode()

    commit_global(global_path, data, revision(global_path) or "", [])

    assert global_path.read_bytes() == data
    assert global_path.with_name("config.toml.bak").read_bytes() == GLOBAL.encode()
    assert load_config().targets


def test_commit_refuses_a_revision_mismatch_and_keeps_the_file(global_path: Path) -> None:
    with pytest.raises(CommitError) as caught:
        commit_global(global_path, b"[daemon]\n", "stale", [])

    assert caught.value.code == "revision_conflict"
    assert global_path.read_bytes() == GLOBAL.encode()


def test_commit_refuses_invalid_bytes_and_writes_nothing(global_path: Path) -> None:
    with pytest.raises(CommitError) as caught:
        commit_global(global_path, b"[daemon]\nport = 'x'\n", revision(global_path) or "", [])

    assert caught.value.code == "invalid"
    assert caught.value.issues
    assert global_path.read_bytes() == GLOBAL.encode()
    assert not global_path.with_name("config.toml.bak").exists()


def test_cross_project_check_blocks_removal_of_a_target_a_project_uses(
    global_path: Path, tmp_path: Path
) -> None:
    root = tmp_path / "proj"
    make_project(root)

    with pytest.raises(CommitError) as caught:
        commit_global(global_path, WITHOUT_B.encode(), revision(global_path) or "", [root])

    assert caught.value.code == "invalid"
    assert caught.value.issues[0].loc[:2] == ("project", root.as_posix())
    assert caught.value.issues[0].msg.startswith(f"Project {root.as_posix()}: ")
    assert global_path.read_bytes() == GLOBAL.encode()


def test_cross_project_check_ignores_roots_without_a_project_file(
    global_path: Path, tmp_path: Path
) -> None:
    commit_global(global_path, WITHOUT_B.encode(), revision(global_path) or "", [tmp_path])

    assert global_path.read_bytes() == WITHOUT_B.encode()


def test_commit_project_creates_a_new_file_with_create_new(
    global_path: Path, tmp_path: Path
) -> None:
    root = tmp_path / "proj"
    root.mkdir()

    commit_project(root, PROJECT.encode(), None)

    path = write.project_config_path(root)
    assert path.read_bytes() == PROJECT.encode()
    assert load_project_config(root, load_config(), None) is not None
    if os.name != "nt":
        assert stat.S_IMODE(path.stat().st_mode) == write.NEW_FILE_MODE


def test_commit_project_refuses_create_new_over_an_existing_file(
    global_path: Path, tmp_path: Path
) -> None:
    root = tmp_path / "proj"
    path = make_project(root)

    with pytest.raises(CommitError) as caught:
        commit_project(root, b"", None)

    assert caught.value.code == "revision_conflict"
    assert path.read_bytes() == PROJECT.encode()


def test_commit_project_validates_against_the_global_config(
    global_path: Path, tmp_path: Path
) -> None:
    root = tmp_path / "proj"
    root.mkdir()

    with pytest.raises(CommitError) as caught:
        commit_project(root, b'[profiles.base]\nimplement = ["missing"]\n', None)

    assert caught.value.code == "invalid"
    assert not write.project_config_path(root).exists()


@pytest.mark.skipif(os.name == "nt", reason="POSIX file modes")
def test_commit_keeps_the_file_mode_and_writes_the_backup_with_mode_0600(
    global_path: Path,
) -> None:
    global_path.chmod(0o640)

    commit_global(global_path, GLOBAL.encode() + b"\n", revision(global_path) or "", [])

    assert stat.S_IMODE(global_path.stat().st_mode) == 0o640
    backup = global_path.with_name("config.toml.bak")
    assert stat.S_IMODE(backup.stat().st_mode) == 0o600


def test_commit_retries_a_replace_that_windows_refuses(
    global_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    real_replace = os.replace
    calls: list[int] = []

    def flaky_replace(source: Path, target: Path) -> None:
        calls.append(1)
        if len(calls) < 3:
            raise PermissionError("in use")
        real_replace(source, target)

    monkeypatch.setattr(write.os, "replace", flaky_replace)
    monkeypatch.setattr(write, "REPLACE_DELAY_S", 0)

    commit_global(global_path, GLOBAL.encode() + b"\n", revision(global_path) or "", [])

    assert len(calls) == 3
    assert global_path.read_bytes() == GLOBAL.encode() + b"\n"


def test_failed_replace_removes_the_temp_file_and_keeps_the_original(
    global_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def refuse(source: Path, target: Path) -> None:
        raise PermissionError("in use")

    monkeypatch.setattr(write.os, "replace", refuse)
    monkeypatch.setattr(write, "REPLACE_DELAY_S", 0)

    with pytest.raises(CommitError) as caught:
        commit_global(global_path, GLOBAL.encode() + b"\n", revision(global_path) or "", [])

    assert caught.value.code == "write_failed"
    assert global_path.read_bytes() == GLOBAL.encode()
    assert leftovers(global_path.parent) == []


def test_commit_writes_through_a_symlink_to_the_real_file(
    global_path: Path, tmp_path: Path
) -> None:
    real = tmp_path / "real dir" / "config.toml"
    real.parent.mkdir()
    real.write_bytes(GLOBAL.encode())
    link = tmp_path / "link.toml"
    try:
        link.symlink_to(real)
    except OSError:
        pytest.skip("symlinks are not available")

    commit_global(link, GLOBAL.encode() + b"\n", revision(link) or "", [])

    assert link.is_symlink()
    assert real.read_bytes() == GLOBAL.encode() + b"\n"


@pytest.mark.parametrize("name", ["with space", "naïve-ü"], ids=["space", "non-ascii"])
def test_commit_handles_paths_with_spaces_and_non_ascii(tmp_path: Path, name: str) -> None:
    path = tmp_path / name / "config.toml"
    path.parent.mkdir()
    path.write_bytes(b"a = 1\n")

    write.commit(path, b"a = 2\n", revision(path), lambda data: [])

    assert path.read_bytes() == b"a = 2\n"
    assert leftovers(path.parent) == []


def test_commit_fails_when_another_process_holds_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "config.toml"
    path.write_bytes(b"a = 1\n")
    holder = (
        "import sys, time\n"
        "from pathlib import Path\n"
        "from refract.config.write import _locked\n"
        "with _locked(Path(sys.argv[1])):\n"
        "    print('held', flush=True)\n"
        "    time.sleep(30)\n"
    )
    process = subprocess.Popen(
        [sys.executable, "-c", holder, str(path)], stdout=subprocess.PIPE, text=True
    )
    try:
        assert process.stdout is not None
        assert process.stdout.readline().strip() == "held"
        monkeypatch.setattr(write, "LOCK_TIMEOUT_S", 0.2)

        with pytest.raises(CommitError) as caught:
            write.commit(path, b"a = 2\n", revision(path), lambda data: [])
    finally:
        process.kill()
        process.wait()

    assert caught.value.code == "locked"
    assert path.read_bytes() == b"a = 1\n"
