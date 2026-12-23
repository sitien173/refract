"""Checkpoint store: capture in and outside Git, excludes, limits, diff, and restore."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

from refract.checkpoints import (
    CheckpointConflict,
    CheckpointPolicy,
    CheckpointTooLarge,
    capture,
    diff,
    load_manifest,
    restore,
)
from tests.orchestration_helpers import repository

POLICY = CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1_000_000, exclude=())
POSIX = os.name != "nt"


def _tree(root: Path, files: dict[str, bytes]) -> Path:
    for name, data in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    return root


@pytest.fixture
def plain(tmp_path: Path) -> Path:
    root = tmp_path / "plain"
    root.mkdir()
    return _tree(root, {
        "src/app.py": b"print('a')\n",
        "README.md": b"line\r\nwith crlf\r\n",
        ".env": b"SECRET=1\n",
        "keys/id_rsa": b"key\n",
        "node_modules/pkg/index.js": b"x\n",
        "build/out.bin": b"\0\1",
        "docs/skip.log": b"log\n",
    })


def test_capture_outside_git_applies_default_secret_and_user_excludes(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    policy = CheckpointPolicy(max_bytes=10_000, max_file_bytes=1_000, exclude=("*.log",))
    result = capture(plain, store, policy)
    entries = load_manifest(store, result.manifest_sha)
    assert sorted(entries) == ["README.md", "src/app.py"]
    assert result.files == 2
    assert result.bytes == len(b"print('a')\n") + len(b"line\r\nwith crlf\r\n")
    assert result.excluded == 5
    readme = entries["README.md"]
    assert (store / "objects" / readme["sha256"][:2] / readme["sha256"]).read_bytes() == b"line\r\nwith crlf\r\n"
    if POSIX:
        assert (store.stat().st_mode & 0o777) == 0o700


def test_capture_in_git_lists_tracked_and_untracked_files_and_still_drops_secrets(tmp_path: Path) -> None:
    root = repository(tmp_path)
    _tree(root, {".gitignore": b"ignored/\n", "ignored/x.txt": b"x", "new.txt": b"n", ".env": b"S=1", "build/kept.txt": b"k"})
    subprocess.run(["git", "-C", str(root), "add", "-f", ".env"], check=True, capture_output=True)
    store = tmp_path / "store"
    result = capture(root, store, POLICY)
    assert sorted(load_manifest(store, result.manifest_sha)) == [".gitignore", "README.md", "build/kept.txt", "new.txt"]
    assert result.excluded == 1


def test_capture_is_stable_and_reuses_the_stat_cache(plain: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    store = tmp_path / "store"
    first = capture(plain, store, POLICY)
    import refract.checkpoints as module

    def fail(*args: object, **kwargs: object) -> str:
        raise AssertionError("hash should come from the stat cache")

    monkeypatch.setattr(module, "_hash_file", fail)
    assert capture(plain, store, POLICY) == first


def test_capture_above_max_bytes_names_the_largest_directories(plain: Path, tmp_path: Path) -> None:
    with pytest.raises(CheckpointTooLarge) as raised:
        capture(plain, tmp_path / "store", CheckpointPolicy(max_bytes=5, max_file_bytes=1_000, exclude=()))
    assert raised.value.largest[:2] == [("README.md", 17), ("src/", 11)]
    assert raised.value.total == 32


def test_large_file_is_hashed_not_stored_and_cannot_be_restored(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    policy = CheckpointPolicy(max_bytes=10_000, max_file_bytes=12, exclude=())
    base = capture(plain, store, policy)
    entry = load_manifest(store, base.manifest_sha)["README.md"]
    assert entry["stored"] is False
    assert not (store / "objects" / entry["sha256"][:2] / entry["sha256"]).exists()
    (plain / "README.md").write_bytes(b"changed")
    changed = capture(plain, store, policy)
    with pytest.raises(CheckpointConflict) as raised:
        restore(plain, store, policy, target_sha=base.manifest_sha, expected_sha=changed.manifest_sha)
    assert raised.value.paths == ["README.md"]
    assert (plain / "README.md").read_bytes() == b"changed"


@pytest.mark.skipif(not POSIX, reason="symlinks and exec bits need POSIX")
def test_symlink_is_stored_as_target_text_and_exec_bit_is_kept(plain: Path, tmp_path: Path) -> None:
    (plain / "link").symlink_to("src/app.py")
    (plain / "src" / "app.py").chmod(0o755)
    store = tmp_path / "store"
    entries = load_manifest(store, capture(plain, store, POLICY).manifest_sha)
    assert entries["link"]["link"] == "src/app.py"
    assert entries["link"]["mode"] == 0o120000
    assert entries["src/app.py"]["mode"] == 0o755


def test_diff_reports_added_modified_deleted_binary_and_filters(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    base = capture(plain, store, POLICY)
    (plain / "src" / "app.py").write_bytes(b"print('b')\n")
    (plain / "src" / "new.py").write_bytes(b"x = 1\n")
    (plain / "README.md").unlink()
    (plain / "data.bin").write_bytes(b"\0\2")
    target = capture(plain, store, POLICY)
    result = diff(store, base.manifest_sha, target.manifest_sha)
    assert [(item.path, item.status, item.binary) for item in result.changed] == [
        ("README.md", "deleted", False),
        ("data.bin", "added", True),
        ("src/app.py", "modified", False),
        ("src/new.py", "added", False),
    ]
    assert "--- a/src/app.py\n+++ b/src/app.py\n" in result.patch
    assert "-print('a')\n+print('b')\n" in result.patch
    assert "+++ /dev/null" in result.patch
    assert "Binary files a/data.bin and b/data.bin differ\n" in result.patch
    only_src = diff(store, base.manifest_sha, target.manifest_sha, ["src"])
    assert [item.path for item in only_src.changed] == ["src/app.py", "src/new.py"]


def test_diff_with_casefold_selects_a_path_in_another_case_and_without_it_does_not(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    base = capture(plain, store, POLICY)
    (plain / "src" / "app.py").write_bytes(b"print('b')\n")
    (plain / "README.md").write_bytes(b"changed\n")
    target = capture(plain, store, POLICY)
    assert diff(store, base.manifest_sha, target.manifest_sha, ["SRC"]).changed == ()
    folded = diff(store, base.manifest_sha, target.manifest_sha, ["SRC"], casefold=True)
    assert [(item.path, item.status) for item in folded.changed] == [("src/app.py", "modified")]
    assert "+print('b')" in folded.patch and "changed" not in folded.patch
    exact = diff(store, base.manifest_sha, target.manifest_sha, ["src"], casefold=True)
    assert [item.path for item in exact.changed] == ["src/app.py"]


def test_diff_patch_exclude_keeps_the_path_in_changed_and_writes_one_marker_line(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    _tree(plain, {"gen/old.js": b"old generated\n", "gen/gone.js": b"gone generated\n", "pkg/min.js": b"keep\n"})
    base = capture(plain, store, POLICY)
    (plain / "src" / "app.py").write_bytes(b"print('b')\n")
    (plain / "gen" / "old.js").write_bytes(b"new generated\n")
    (plain / "gen" / "gone.js").unlink()
    _tree(plain, {"gen/sub/new.js": b"added generated\n", "gen/blob.bin": b"\0\1", "pkg/min.js": b"changed\n"})
    target = capture(plain, store, POLICY)
    plain_result = diff(store, base.manifest_sha, target.manifest_sha)
    result = diff(store, base.manifest_sha, target.manifest_sha, patch_exclude=("gen/", "min.js"))
    assert [(item.path, item.status, item.binary) for item in result.changed] == [
        (item.path, item.status, item.binary) for item in plain_result.changed
    ]
    assert {item.path: item.patch_excluded for item in result.changed} == {
        "gen/blob.bin": True, "gen/gone.js": True, "gen/old.js": True, "gen/sub/new.js": True,
        "pkg/min.js": True, "src/app.py": False,
    }
    assert not any(item.patch_excluded for item in plain_result.changed)
    for path in ("gen/blob.bin", "gen/gone.js", "gen/old.js", "gen/sub/new.js", "pkg/min.js"):
        assert f"Generated file a/{path} and b/{path} differ\n" in result.patch
        assert f"--- a/{path}" not in result.patch and f"+++ b/{path}" not in result.patch
    assert "Binary files" not in result.patch
    for text in ("generated", "changed", "keep"):
        assert text not in result.patch
    assert "-print('a')\n+print('b')\n" in result.patch
    assert result.patch.count("Generated file ") == 5
    assert all(not item.patch_excluded for item in diff(store, base.manifest_sha, target.manifest_sha, patch_exclude=()).changed)


def test_diff_patch_exclude_applies_after_the_path_filter(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    base = capture(plain, store, POLICY)
    _tree(plain, {"gen/a.js": b"one\n", "src/new.py": b"x = 1\n"})
    target = capture(plain, store, POLICY)
    result = diff(store, base.manifest_sha, target.manifest_sha, ["gen"], ("gen/",))
    assert [(item.path, item.patch_excluded) for item in result.changed] == [("gen/a.js", True)]
    assert result.patch == "Generated file a/gen/a.js and b/gen/a.js differ\n"


def test_restore_rewrites_and_deletes_selected_paths_and_records_pre_restore(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    base = capture(plain, store, POLICY)
    (plain / "src" / "app.py").write_bytes(b"changed\n")
    (plain / "src" / "extra.py").write_bytes(b"extra\n")
    (plain / "README.md").write_bytes(b"keep me\n")
    current = capture(plain, store, POLICY)
    before, written = restore(plain, store, POLICY, target_sha=base.manifest_sha, expected_sha=current.manifest_sha, paths=["src"])
    assert written == ["src/app.py", "src/extra.py"]
    assert before.manifest_sha == current.manifest_sha
    assert (plain / "src" / "app.py").read_bytes() == b"print('a')\n"
    assert not (plain / "src" / "extra.py").exists()
    assert (plain / "README.md").read_bytes() == b"keep me\n"
    assert not list(plain.rglob(".refract-restore-*"))


def test_restore_refuses_when_a_path_changed_since_expected(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    base = capture(plain, store, POLICY)
    (plain / "src" / "app.py").write_bytes(b"one\n")
    expected = capture(plain, store, POLICY)
    (plain / "src" / "app.py").write_bytes(b"two\n")
    with pytest.raises(CheckpointConflict) as raised:
        restore(plain, store, POLICY, target_sha=base.manifest_sha, expected_sha=expected.manifest_sha)
    assert raised.value.paths == ["src/app.py"]
    assert (plain / "src" / "app.py").read_bytes() == b"two\n"


@pytest.mark.skipif(not POSIX, reason="directory symlinks need POSIX")
def test_restore_refuses_to_write_through_a_symlinked_parent_unless_it_deletes_the_link(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    outside = tmp_path / "outside"
    outside.mkdir()
    base = capture(plain, store, POLICY)
    (plain / "src" / "app.py").unlink()
    (plain / "src").rmdir()
    (plain / "src").symlink_to(outside, target_is_directory=True)
    current = capture(plain, store, POLICY)
    with pytest.raises(CheckpointConflict) as raised:
        restore(plain, store, POLICY, target_sha=base.manifest_sha, expected_sha=current.manifest_sha, paths=["src/app.py"])
    assert raised.value.paths == ["src/app.py"]
    assert list(outside.iterdir()) == []
    _, written = restore(plain, store, POLICY, target_sha=base.manifest_sha, expected_sha=current.manifest_sha)
    assert written == ["src", "src/app.py"]
    assert not (plain / "src").is_symlink()
    assert (plain / "src" / "app.py").read_bytes() == b"print('a')\n"
    assert list(outside.iterdir()) == []


def test_restore_refuses_to_overwrite_a_git_ignored_file(tmp_path: Path) -> None:
    root = repository(tmp_path)
    store = tmp_path / "store"
    (root / "notes.txt").write_bytes(b"checkpoint\n")
    base = capture(root, store, POLICY)
    (root / "notes.txt").unlink()
    expected = capture(root, store, POLICY)
    (root / ".git" / "info" / "exclude").write_text("notes.txt\n", encoding="utf-8")
    (root / "notes.txt").write_bytes(b"user data\n")
    with pytest.raises(CheckpointConflict) as raised:
        restore(root, store, POLICY, target_sha=base.manifest_sha, expected_sha=expected.manifest_sha)
    assert raised.value.paths == ["notes.txt"]
    assert (root / "notes.txt").read_bytes() == b"user data\n"


@pytest.mark.skipif(not POSIX, reason="directory symlinks need POSIX")
def test_capture_in_git_skips_tracked_files_under_a_symlinked_parent(tmp_path: Path) -> None:
    root = repository(tmp_path)
    _tree(root, {"dir/file.txt": b"inside\n"})
    subprocess.run(["git", "-C", str(root), "add", "dir/file.txt"], check=True, capture_output=True)
    outside = _tree(tmp_path / "outside", {"file.txt": b"outside\n"})
    (root / "dir" / "file.txt").unlink()
    (root / "dir").rmdir()
    (root / "dir").symlink_to(outside, target_is_directory=True)
    store = tmp_path / "store"
    entries = load_manifest(store, capture(root, store, POLICY).manifest_sha)
    assert "dir/file.txt" not in entries
    assert entries["dir"]["link"] == str(outside)
    assert not any(item.read_bytes() == b"outside\n" for item in (store / "objects").rglob("*") if item.is_file())


def test_restore_hashes_current_files_without_the_stat_cache(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    app = plain / "src" / "app.py"
    base = capture(plain, store, POLICY)
    app.write_bytes(b"print('b')\n")
    expected = capture(plain, store, POLICY)
    kept = app.stat()
    app.write_bytes(b"print('c')\n")
    os.utime(app, ns=(kept.st_atime_ns, kept.st_mtime_ns))
    with pytest.raises(CheckpointConflict) as raised:
        restore(plain, store, POLICY, target_sha=base.manifest_sha, expected_sha=expected.manifest_sha)
    assert raised.value.paths == ["src/app.py"]
    assert app.read_bytes() == b"print('c')\n"


def test_restore_replaces_a_directory_with_a_file_and_back(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    tree = capture(plain, store, POLICY)
    (plain / "src" / "app.py").unlink()
    (plain / "src").rmdir()
    (plain / "src").write_bytes(b"flat\n")
    flat = capture(plain, store, POLICY)
    _, written = restore(plain, store, POLICY, target_sha=tree.manifest_sha, expected_sha=flat.manifest_sha)
    assert written == ["src", "src/app.py"]
    assert (plain / "src" / "app.py").read_bytes() == b"print('a')\n"
    _, written = restore(plain, store, POLICY, target_sha=flat.manifest_sha, expected_sha=tree.manifest_sha)
    assert written == ["src", "src/app.py"]
    assert (plain / "src").read_bytes() == b"flat\n"


def test_restore_refuses_a_directory_swap_that_would_remove_an_excluded_file(plain: Path, tmp_path: Path) -> None:
    store = tmp_path / "store"
    policy = CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1_000_000, exclude=("*.log",))
    (plain / "src").rename(plain / "moved")
    (plain / "src").write_bytes(b"flat\n")
    flat = capture(plain, store, policy)
    (plain / "src").unlink()
    (plain / "moved").rename(plain / "src")
    (plain / "src" / "debug.log").write_bytes(b"user log\n")
    tree = capture(plain, store, policy)
    with pytest.raises(CheckpointConflict) as raised:
        restore(plain, store, policy, target_sha=flat.manifest_sha, expected_sha=tree.manifest_sha)
    assert raised.value.paths == ["src"]
    assert (plain / "src" / "app.py").read_bytes() == b"print('a')\n"
    assert (plain / "src" / "debug.log").read_bytes() == b"user log\n"


@pytest.mark.skipif(sys.platform == "win32", reason="the store path must sit inside the root")
def test_capture_skips_a_store_inside_the_root(plain: Path) -> None:
    store = plain / "cache-store"
    entries = load_manifest(store, capture(plain, store, POLICY).manifest_sha)
    assert not any(path.startswith("cache-store") for path in entries)
