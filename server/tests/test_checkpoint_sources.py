"""Checkpoint sources: per-root stat caches, materialize, and pull_paths."""

from __future__ import annotations

import asyncio
import hashlib
import json
import os
import shutil
import subprocess
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from refract.api.mcp.responses import MAX_RESPONSE_BYTES
from refract.checkpoints import (
    CheckpointConflict,
    CheckpointMissing,
    CheckpointPolicy,
    _write_object_bytes,
    capture,
    load_manifest,
    materialize,
    pull_paths,
)
from refract.store.pool import run_db
from tests.orchestration_helpers import BlockingDrivers, repository
from tests.test_server import _connected_client

POLICY = CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1_000_000, exclude=())
POSIX = os.name != "nt"
MTIME_NS = 1_700_000_000_000_000_000


def _tree(root: Path, files: dict[str, bytes]) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    return root


def _same_mtime(root: Path) -> None:
    for path in root.rglob("*"):
        if path.is_file():
            os.utime(path, ns=(MTIME_NS, MTIME_NS))


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _link_dir(link: Path, target: Path) -> None:
    """A directory symlink on POSIX, and a junction on Windows, which needs no privilege."""
    if POSIX:
        link.symlink_to(target, target_is_directory=True)
    else:
        subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], check=True, capture_output=True)


# Task 1: per-root stat caches


def test_roots_with_equal_path_size_and_mtime_keep_their_own_hashes(tmp_path: Path) -> None:
    store = tmp_path / "store"
    first = _tree(tmp_path / "first", {"data.txt": b"aaaa"})
    second = _tree(tmp_path / "second", {"data.txt": b"bbbb"})
    _same_mtime(first)
    _same_mtime(second)
    one = capture(first, store, POLICY, cache_name="stat-cache-first.json")
    two = capture(second, store, POLICY, cache_name="stat-cache-second.json")
    assert load_manifest(store, one.manifest_sha)["data.txt"]["sha256"] == _sha(b"aaaa")
    assert load_manifest(store, two.manifest_sha)["data.txt"]["sha256"] == _sha(b"bbbb")


def test_capture_writes_the_named_cache_and_leaves_the_default_cache_alone(tmp_path: Path) -> None:
    store = tmp_path / "store"
    root = _tree(tmp_path / "root", {"a.txt": b"a"})
    capture(root, store, POLICY, cache_name="stat-cache-one.json")
    assert (store / "stat-cache-one.json").is_file()
    assert not (store / "stat-cache.json").exists()
    capture(root, store, POLICY)
    assert (store / "stat-cache.json").is_file()


@pytest.mark.parametrize("name", ["", "..", "../x.json", "sub/x.json", "sub\\x.json"])
def test_capture_refuses_a_cache_name_that_is_not_a_file_name(tmp_path: Path, name: str) -> None:
    root = _tree(tmp_path / "root", {"a.txt": b"a"})
    with pytest.raises(ValueError, match="stat cache name"):
        capture(root, tmp_path / "store", POLICY, cache_name=name)
    assert not (tmp_path / "x.json").exists()


def test_concurrent_captures_of_two_roots_match_each_root(tmp_path: Path) -> None:
    store = tmp_path / "store"
    files = {f"pkg/file{index}.txt": b"x" * 8 for index in range(30)}
    roots = {
        "one": _tree(tmp_path / "one", {name: data.replace(b"x", b"1") for name, data in files.items()}),
        "two": _tree(tmp_path / "two", {name: data.replace(b"x", b"2") for name, data in files.items()}),
    }
    for root in roots.values():
        _same_mtime(root)
    expected = {
        name: capture(root, tmp_path / f"fresh-{name}", POLICY, use_cache=False).manifest_sha
        for name, root in roots.items()
    }
    barrier = threading.Barrier(2)

    def run(name: str) -> str:
        barrier.wait(timeout=10)
        return capture(roots[name], store, POLICY, cache_name=f"stat-cache-{name}.json").manifest_sha

    for _round in range(3):
        with ThreadPoolExecutor(max_workers=2) as pool:
            futures = {name: pool.submit(run, name) for name in roots}
            actual = {name: future.result(timeout=30) for name, future in futures.items()}
        assert actual == expected
    assert expected["one"] != expected["two"]


# Task 1: materialize


def _source_tree(tmp_path: Path) -> Path:
    root = _tree(tmp_path / "source", {
        "src/app.py": b"print('a')\n",
        "src/deep/mod.py": b"x = 1\n",
        "README.md": b"line\r\nwith crlf\r\n",
        "bin/blob.dat": b"\0\1\2\3",
        "empty.txt": b"",
    })
    if POSIX:
        os.chmod(root / "src" / "app.py", 0o755)
        os.symlink("src/app.py", root / "link-to-app")
    return root


@pytest.mark.parametrize("existing", [False, True], ids=["missing", "empty-directory"])
def test_materialize_gives_a_directory_whose_capture_equals_the_manifest(tmp_path: Path, existing: bool) -> None:
    store = tmp_path / "store"
    source = capture(_source_tree(tmp_path), store, POLICY)
    dest = tmp_path / "workspace"
    if existing:
        dest.mkdir()
    count = materialize(store, source.manifest_sha, dest)
    assert count == source.files
    assert capture(dest, tmp_path / "other-store", POLICY).manifest_sha == source.manifest_sha
    assert (dest / "src" / "deep" / "mod.py").read_bytes() == b"x = 1\n"
    if POSIX:
        assert os.readlink(dest / "link-to-app") == "src/app.py"
        assert os.access(dest / "src" / "app.py", os.X_OK)


def test_materialize_refuses_a_destination_that_is_not_empty(tmp_path: Path) -> None:
    store = tmp_path / "store"
    source = capture(_source_tree(tmp_path), store, POLICY)
    dest = _tree(tmp_path / "workspace", {"keep.txt": b"mine"})
    with pytest.raises(CheckpointConflict, match="not empty"):
        materialize(store, source.manifest_sha, dest)
    assert sorted(path.name for path in dest.iterdir()) == ["keep.txt"]


def test_materialize_refuses_a_destination_that_is_a_file(tmp_path: Path) -> None:
    store = tmp_path / "store"
    source = capture(_source_tree(tmp_path), store, POLICY)
    dest = tmp_path / "workspace"
    dest.write_bytes(b"file")
    with pytest.raises(CheckpointConflict, match="not a directory"):
        materialize(store, source.manifest_sha, dest)
    assert dest.read_bytes() == b"file"


def test_materialize_refuses_files_without_stored_content_and_writes_nothing(tmp_path: Path) -> None:
    store = tmp_path / "store"
    policy = CheckpointPolicy(max_bytes=10_000, max_file_bytes=12, exclude=())
    source = capture(_source_tree(tmp_path), store, policy)
    dest = tmp_path / "workspace"
    with pytest.raises(CheckpointConflict) as raised:
        materialize(store, source.manifest_sha, dest)
    assert "README.md" in raised.value.paths
    assert "max_file_bytes" in raised.value.reason
    assert not dest.exists()


def test_materialize_refuses_an_entry_that_sits_under_another_entry(tmp_path: Path) -> None:
    store = tmp_path / "store"
    blob = _write_object_bytes(store, b"x")
    entries = [
        {"path": "a", "mode": 0o644, "size": 1, "sha256": blob},
        {"path": "a/b", "mode": 0o644, "size": 1, "sha256": blob},
    ]
    manifest = _write_object_bytes(
        store, json.dumps({"version": 1, "entries": entries}, sort_keys=True).encode("utf-8"),
    )
    dest = tmp_path / "workspace"
    with pytest.raises(CheckpointConflict) as raised:
        materialize(store, manifest, dest)
    assert raised.value.paths == ["a/b"]
    assert not dest.exists()


def test_materialize_names_a_manifest_that_is_not_in_the_store(tmp_path: Path) -> None:
    with pytest.raises(CheckpointMissing):
        materialize(tmp_path / "store", "0" * 64, tmp_path / "workspace")
    assert not (tmp_path / "workspace").exists()


# Task 1: pull_paths


def _pair(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A store, plus a consumer workspace and a producer workspace that start from the same tree."""
    store = tmp_path / "store"
    base = {
        "src/a.py": b"a = 1\n",
        "src/old.py": b"old\n",
        "src/same.py": b"same\n",
        "docs/guide.md": b"guide\n",
        "other/x.txt": b"x\n",
    }
    return store, _tree(tmp_path / "consumer", base), _tree(tmp_path / "producer", base)


def test_pull_paths_writes_changes_and_deletes_removals_inside_the_paths_only(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    (producer / "src" / "old.py").unlink()
    (producer / "src" / "new.py").write_bytes(b"new\n")
    (producer / "docs" / "guide.md").write_bytes(b"producer guide\n")
    (producer / "other" / "x.txt").write_bytes(b"producer x\n")
    handoff = capture(producer, store, POLICY)
    (consumer / "docs" / "mine.md").write_bytes(b"consumer file\n")
    (consumer / "other" / "x.txt").write_bytes(b"consumer x\n")
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["src"])
    assert changed == ["src/a.py", "src/new.py", "src/old.py"]
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 2\n"
    assert (consumer / "src" / "new.py").read_bytes() == b"new\n"
    assert not (consumer / "src" / "old.py").exists()
    assert (consumer / "src" / "same.py").read_bytes() == b"same\n"
    assert (consumer / "docs" / "guide.md").read_bytes() == b"guide\n"
    assert (consumer / "docs" / "mine.md").read_bytes() == b"consumer file\n"
    assert (consumer / "other" / "x.txt").read_bytes() == b"consumer x\n"


def _fs_ignores_case(tmp_path: Path) -> bool:
    probe = tmp_path / "CaseProbe"
    probe.mkdir()
    return (tmp_path / "caseprobe").exists()


def test_pull_paths_with_a_claim_in_another_case_writes_the_manifest_spelling_and_deletes_nothing(tmp_path: Path) -> None:
    if not _fs_ignores_case(tmp_path):
        pytest.skip("The file system tells src and SRC apart, so the claim SRC names no directory.")
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    handoff = capture(producer, store, POLICY)
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["SRC"], casefold=True)
    assert changed == ["src/a.py"]
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 2\n"
    assert (consumer / "src" / "old.py").read_bytes() == b"old\n"
    assert (consumer / "src" / "same.py").read_bytes() == b"same\n"
    assert sorted(path.relative_to(consumer).as_posix() for path in consumer.rglob("*.py")) == [
        "src/a.py", "src/old.py", "src/same.py",
    ]


def test_pull_paths_with_a_claim_in_another_case_still_deletes_what_the_handoff_removed(tmp_path: Path) -> None:
    if not _fs_ignores_case(tmp_path):
        pytest.skip("The file system tells src and SRC apart, so the claim SRC names no directory.")
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    (producer / "src" / "old.py").unlink()
    handoff = capture(producer, store, POLICY)
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["SRC"], casefold=True)
    assert sorted(item.casefold() for item in changed) == ["src/a.py", "src/old.py"]
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 2\n"
    assert not (consumer / "src" / "old.py").exists()
    assert (consumer / "src" / "same.py").read_bytes() == b"same\n"


def test_pull_paths_accepts_a_single_file_and_ignores_the_rest_of_its_directory(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    (producer / "src" / "old.py").unlink()
    handoff = capture(producer, store, POLICY)
    assert pull_paths(store, consumer, handoff.manifest_sha, ["src/a.py"]) == ["src/a.py"]
    assert (consumer / "src" / "old.py").exists()


def test_pull_paths_with_no_paths_changes_nothing(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    handoff = capture(producer, store, POLICY)
    assert pull_paths(store, consumer, handoff.manifest_sha, []) == []
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 1\n"


def test_pull_paths_keeps_secret_excluded_and_default_excluded_files(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "old.py").unlink()
    handoff = capture(producer, store, POLICY)
    for name in ("src/.env", "src/node_modules/pkg/index.js", "src/debug.log"):
        _tree(consumer, {name: b"local"})
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["src"], exclude=("*.log",))
    assert changed == ["src/old.py"]
    for name in ("src/.env", "src/node_modules/pkg/index.js", "src/debug.log"):
        assert (consumer / name).read_bytes() == b"local"


def _build_pair(tmp_path: Path) -> tuple[Path, Path, Path, dict[str, bytes]]:
    """A store, a consumer, and a producer that start from a base with tracked files under build/."""
    base = {"build/keep.py": b"keep\n", "build/old.py": b"old\n", "src/a.py": b"a\n"}
    producer = _tree(tmp_path / "producer", base)
    (producer / "build" / "old.py").unlink()
    (producer / "build" / "keep.py").write_bytes(b"new keep\n")
    return tmp_path / "store", _tree(tmp_path / "consumer", base), producer, base


def test_pull_paths_with_base_paths_deletes_and_writes_files_under_a_default_excluded_directory(tmp_path: Path) -> None:
    store, consumer, producer, base = _build_pair(tmp_path)
    handoff = capture(producer, store, POLICY, base_paths=base)
    _tree(consumer, {"node_modules/pkg/index.js": b"local", "build/node_modules/x.js": b"local", "build/.env": b"S=1"})
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["build"], base_paths=base)
    assert changed == ["build/keep.py", "build/old.py"]
    assert not (consumer / "build" / "old.py").exists()
    assert (consumer / "build" / "keep.py").read_bytes() == b"new keep\n"
    for name in ("node_modules/pkg/index.js", "build/node_modules/x.js", "build/.env"):
        assert (consumer / name).read_bytes() in (b"local", b"S=1")


def test_pull_paths_without_base_paths_leaves_a_default_excluded_directory_alone(tmp_path: Path) -> None:
    store, consumer, producer, base = _build_pair(tmp_path)
    (producer / "build" / "keep.py").write_bytes(b"keep\n")
    handoff = capture(producer, store, POLICY, base_paths=base)
    assert pull_paths(store, consumer, handoff.manifest_sha, ["build"]) == []
    assert (consumer / "build" / "old.py").read_bytes() == b"old\n"


def test_pull_paths_with_base_paths_keeps_a_file_that_matches_an_exclude_glob(tmp_path: Path) -> None:
    store, consumer, producer, base = _build_pair(tmp_path)
    handoff = capture(producer, store, POLICY, base_paths=base)
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["build"], exclude=("old*",), base_paths=base)
    assert changed == ["build/keep.py"]
    assert (consumer / "build" / "old.py").read_bytes() == b"old\n"


def test_pull_paths_with_base_paths_reaches_a_default_excluded_directory_below_a_claimed_directory(tmp_path: Path) -> None:
    store = tmp_path / "store"
    base = {"pkg/dist/old.py": b"old\n", "pkg/dist/keep.py": b"keep\n", "pkg/mod.py": b"mod\n"}
    producer = _tree(tmp_path / "producer", base)
    (producer / "pkg" / "dist" / "old.py").unlink()
    handoff = capture(producer, store, POLICY, base_paths=base)
    consumer = _tree(tmp_path / "consumer", base)
    _tree(consumer, {"pkg/dist/node_modules/x.js": b"local"})
    assert pull_paths(store, consumer, handoff.manifest_sha, ["pkg"], base_paths=base) == ["pkg/dist/old.py"]
    assert (consumer / "pkg" / "dist" / "node_modules" / "x.js").read_bytes() == b"local"


def test_pull_paths_refuses_unsafe_paths_and_writes_nothing(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    handoff = capture(producer, store, POLICY)
    for unsafe in ("../outside", "/abs", "src/../../outside"):
        with pytest.raises(ValueError, match="unsafe checkpoint path"):
            pull_paths(store, consumer, handoff.manifest_sha, ["src", unsafe])
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 1\n"


def test_pull_paths_refuses_to_write_through_a_linked_parent(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    handoff = capture(producer, store, POLICY)
    outside = _tree(tmp_path / "outside", {"a.py": b"outside\n"})
    shutil.rmtree(consumer / "src")
    _link_dir(consumer / "src", outside)
    with pytest.raises(CheckpointConflict) as raised:
        pull_paths(store, consumer, handoff.manifest_sha, ["src/a.py"])
    assert raised.value.paths == ["src/a.py"]
    assert (outside / "a.py").read_bytes() == b"outside\n"


def test_pull_paths_never_deletes_or_writes_outside_the_root_through_a_nested_link(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (producer / "src" / "a.py").write_bytes(b"a = 2\n")
    handoff = capture(producer, store, POLICY)
    outside = _tree(tmp_path / "outside", {"keep.txt": b"outside\n"})
    _link_dir(consumer / "src" / "linked", outside)
    assert pull_paths(store, consumer, handoff.manifest_sha, ["src"]) == (
        ["src/a.py", "src/linked"] if POSIX else ["src/a.py"]
    )
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 2\n"
    assert sorted(path.name for path in outside.iterdir()) == ["keep.txt"]
    assert (outside / "keep.txt").read_bytes() == b"outside\n"


@pytest.mark.skipif(not POSIX, reason="a directory symlink is a file entry only on POSIX")
def test_pull_paths_replaces_a_symlink_at_the_path_and_leaves_its_target_alone(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    handoff = capture(producer, store, POLICY)
    outside = _tree(tmp_path / "outside", {"a.py": b"outside\n"})
    shutil.rmtree(consumer / "src")
    _link_dir(consumer / "src", outside)
    changed = pull_paths(store, consumer, handoff.manifest_sha, ["src"])
    assert changed == ["src", "src/a.py", "src/old.py", "src/same.py"]
    assert not (consumer / "src").is_symlink()
    assert (consumer / "src" / "a.py").read_bytes() == b"a = 1\n"
    assert (outside / "a.py").read_bytes() == b"outside\n"


def test_pull_paths_replaces_a_file_with_a_directory_of_the_same_name(tmp_path: Path) -> None:
    store, consumer, producer = _pair(tmp_path)
    (consumer / "pkg").write_bytes(b"old file\n")
    _tree(producer / "pkg", {"mod.py": b"mod = 1\n"})
    handoff = capture(producer, store, POLICY)
    assert pull_paths(store, consumer, handoff.manifest_sha, ["pkg"]) == ["pkg", "pkg/mod.py"]
    assert (consumer / "pkg" / "mod.py").read_bytes() == b"mod = 1\n"


def test_pull_paths_refuses_content_that_the_store_does_not_hold(tmp_path: Path) -> None:
    store = tmp_path / "store"
    policy = CheckpointPolicy(max_bytes=10_000, max_file_bytes=6, exclude=())
    consumer = _tree(tmp_path / "consumer", {"src/a.py": b"1\n"})
    producer = _tree(tmp_path / "producer", {"src/a.py": b"larger than six bytes\n"})
    handoff = capture(producer, store, policy)
    with pytest.raises(CheckpointConflict) as raised:
        pull_paths(store, consumer, handoff.manifest_sha, ["src"])
    assert raised.value.paths == ["src/a.py"]
    assert (consumer / "src" / "a.py").read_bytes() == b"1\n"


def test_pull_paths_replaces_a_directory_with_a_file(tmp_path: Path) -> None:
    store = tmp_path / "store"
    producer = _tree(tmp_path / "producer", {"src/pkg": b"now a file\n"})
    consumer = _tree(tmp_path / "consumer", {"src/pkg/mod.py": b"old\n"})
    handoff = capture(producer, store, POLICY)
    assert pull_paths(store, consumer, handoff.manifest_sha, ["src"]) == ["src/pkg", "src/pkg/mod.py"]
    assert (consumer / "src" / "pkg").read_bytes() == b"now a file\n"


def test_pull_paths_refuses_a_directory_swap_that_would_remove_a_secret_file(tmp_path: Path) -> None:
    store = tmp_path / "store"
    producer = _tree(tmp_path / "producer", {"src/pkg": b"now a file\n"})
    consumer = _tree(tmp_path / "consumer", {"src/pkg/mod.py": b"old\n", "src/pkg/.env": b"SECRET=1\n"})
    handoff = capture(producer, store, POLICY)
    with pytest.raises(CheckpointConflict) as raised:
        pull_paths(store, consumer, handoff.manifest_sha, ["src"])
    assert raised.value.paths == ["src/pkg"]
    assert (consumer / "src" / "pkg" / ".env").read_bytes() == b"SECRET=1\n"
    assert (consumer / "src" / "pkg" / "mod.py").read_bytes() == b"old\n"


# Task 2: the checkpoint tool with source and op=pull

PHASES = [
    {"number": 1, "title": "Code", "files": ["src"], "depends_on": []},
    {"number": 2, "title": "Docs", "files": ["docs"], "depends_on": [1]},
    {"number": 3, "title": "Other", "files": ["misc"], "depends_on": []},
]
BASE_FILES = {"src/a.py": b"one\n", "src/gone.py": b"gone\n", "docs/guide.md": b"guide\n"}


async def _call(client, name: str, arguments: dict) -> dict:
    response = await client.call_tool(name, arguments)
    text = response.content[0].text
    assert len(text.encode("utf-8")) < MAX_RESPONSE_BYTES
    payload = json.loads(text)
    return {"error": payload} if response.is_error else payload


async def _board(client, root: Path) -> dict:
    base = {"path": str(root), "slug": "parallel"}
    await _call(client, "board_write", {**base, "op": "create", "data": {"phases": PHASES}})
    claims = {"1": ["src"], "2": ["docs"], "3": ["misc"]}
    await _call(client, "board_write", {**base, "op": "claims", "expected_revision": 1, "data": {"claims": claims}})
    return base


def _board_id(runtime, base: dict) -> str:
    return runtime.database.board(runtime.resolve_project(base["path"]).id, base["slug"]).id


async def _workspace(runtime, base: dict, phase: int, files: dict[str, bytes], state: str = "ready") -> Path:
    root = _tree(runtime.database.results_dir.parent / "ws" / f"phase{phase}", files)
    created = await run_db(
        runtime.database.create_workspace, _board_id(runtime, base), phase, str(root), "base-checkpoint",
    )
    if state != "creating":
        await run_db(runtime.database.set_workspace_state, created.id, state)
    return root


async def _capture(client, base: dict, label: str, *, phase: int | None, source: str = "checkout") -> dict:
    arguments = {**base, "op": "capture", "label": label, "source": source}
    if phase is not None:
        arguments["phase"] = phase
    return await _call(client, "checkpoint", arguments)


def _pull(base: dict, *, phase: int | None, from_phase: int | None) -> dict:
    arguments: dict = dict(base, op="pull")
    if phase is not None:
        arguments["phase"] = phase
    if from_phase is not None:
        arguments["from_phase"] = from_phase
    return arguments


def _pull_rows(runtime) -> list[tuple[int, int, str]]:
    rows = runtime.database._connection.execute(
        "SELECT consumer_phase, producer_phase, checkpoint_id FROM pulls ORDER BY consumer_phase, producer_phase"
    ).fetchall()
    return [(row[0], row[1], row[2]) for row in rows]


@pytest.mark.asyncio
async def test_capture_from_a_workspace_stores_its_files_with_its_own_cache_and_source(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", {"src/a.py": b"checkout\n"})
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        workspace = await _workspace(runtime, base, 1, {"src/a.py": b"workspace\n", "src/w.py": b"w\n", ".env": b"S=1\n"})
        checkout = (await _capture(client, base, "base", phase=None))["checkpoint"]
        captured = (await _capture(client, base, "handoff", phase=1, source="workspace"))["checkpoint"]
        assert (checkout["files"], captured["files"]) == (1, 2)
        assert captured["excluded"] == 1
        store = runtime.database.results_dir.parent / "checkpoints" / runtime.resolve_project(str(project)).id
        rows = {item.id: item for item in runtime.database.checkpoints(_board_id(runtime, base))}
        assert (rows[checkout["id"]].source, rows[captured["id"]].source) == ("checkout", "workspace")
        assert sorted(load_manifest(store, rows[captured["id"]].manifest_sha)) == ["src/a.py", "src/w.py"]
        assert sorted(load_manifest(store, rows[checkout["id"]].manifest_sha)) == ["src/a.py"]
        assert (store / "stat-cache.json").is_file()
        assert len(list(store.glob("stat-cache-*.json"))) == 1
        assert workspace.is_dir()


@pytest.mark.asyncio
async def test_capture_from_a_workspace_needs_a_phase_with_a_ready_workspace(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", {"src/a.py": b"one\n"})
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        await _workspace(runtime, base, 2, {"docs/x.md": b"x\n"}, state="creating")
        no_phase = await _capture(client, base, "handoff", phase=None, source="workspace")
        assert no_phase["error"]["code"] == "invalid_request"
        missing = await _capture(client, base, "handoff", phase=1, source="workspace")
        assert missing["error"]["code"] == "invalid_state"
        assert "no workspace" in missing["error"]["message"]
        building = await _capture(client, base, "handoff", phase=2, source="workspace")
        assert building["error"]["code"] == "invalid_state"
        assert "creating" in building["error"]["message"]


@pytest.mark.asyncio
async def test_source_workspace_is_refused_for_ops_other_than_capture(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", {"src/a.py": b"one\n"})
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        await _workspace(runtime, base, 1, BASE_FILES)
        first = (await _capture(client, base, "base", phase=1, source="workspace"))["checkpoint"]
        refused = await _call(client, "checkpoint", {
            **base, "op": "diff", "base": first["id"], "target": first["id"], "source": "workspace",
        })
        assert refused["error"]["code"] == "invalid_request"
        assert "op=capture" in refused["error"]["message"]


@pytest.mark.asyncio
async def test_pull_writes_the_producer_claims_from_the_latest_handoff_deletes_removed_paths_and_records_a_pull(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        producer = await _workspace(runtime, base, 1, BASE_FILES)
        consumer = await _workspace(runtime, base, 2, BASE_FILES)
        (producer / "src" / "a.py").write_bytes(b"two\n")
        await _capture(client, base, "handoff", phase=1, source="workspace")
        (producer / "src" / "a.py").write_bytes(b"three\n")
        (producer / "src" / "gone.py").unlink()
        (producer / "src" / "new.py").write_bytes(b"new\n")
        (producer / "docs" / "guide.md").write_bytes(b"producer docs\n")
        latest = (await _capture(client, base, "handoff", phase=1, source="workspace"))["checkpoint"]
        (producer / "src" / "a.py").write_bytes(b"four\n")
        await _capture(client, base, "candidate", phase=1, source="workspace")
        (consumer / "docs" / "guide.md").write_bytes(b"consumer docs\n")
        pulled = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert pulled["pull"] == {"phase": 2, "from_phase": 1, "checkpoint": latest["id"]}
        assert pulled["written"] == ["src/a.py", "src/gone.py", "src/new.py"]
        assert (consumer / "src" / "a.py").read_bytes() == b"three\n"
        assert (consumer / "src" / "new.py").read_bytes() == b"new\n"
        assert not (consumer / "src" / "gone.py").exists()
        assert (consumer / "docs" / "guide.md").read_bytes() == b"consumer docs\n"
        assert _pull_rows(runtime) == [(2, 1, latest["id"])]
        assert (producer / "src" / "a.py").read_bytes() == b"four\n"
        assert runtime.database.stale_pulls(_board_id(runtime, base)) == []
        newer = (await _capture(client, base, "handoff", phase=1, source="workspace"))["checkpoint"]
        stale = runtime.database.stale_pulls(_board_id(runtime, base))
        assert [(item.consumer_phase, item.producer_phase, item.pulled_checkpoint, item.latest_handoff) for item in stale] == [
            (2, 1, latest["id"], newer["id"]),
        ]


@pytest.mark.asyncio
async def test_a_workspace_capture_stores_the_claims_of_its_phase_and_a_pull_still_works_after_they_are_released(
    tmp_path, monkeypatch,
):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        producer = await _workspace(runtime, base, 1, BASE_FILES)
        consumer = await _workspace(runtime, base, 2, BASE_FILES)
        (producer / "src" / "a.py").write_bytes(b"two\n")
        (producer / "src" / "gone.py").unlink()
        latest = (await _capture(client, base, "handoff", phase=1, source="workspace"))["checkpoint"]
        assert runtime.database.checkpoint(latest["id"]).paths == ("src",)
        checkout = (await _capture(client, base, "base", phase=None))["checkpoint"]
        assert runtime.database.checkpoint(checkout["id"]).paths is None
        board = runtime.database.board_by_id(_board_id(runtime, base))
        runtime.database.set_claims(board.id, board.revision, {1: []}, casefold=False)
        pulled = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert pulled["written"] == ["src/a.py", "src/gone.py"]
        assert (consumer / "src" / "a.py").read_bytes() == b"two\n"
        assert not (consumer / "src" / "gone.py").exists()
        assert _pull_rows(runtime) == [(2, 1, latest["id"])]


@pytest.mark.asyncio
async def test_pull_of_a_handoff_without_a_stored_scope_returns_invalid_state_and_records_nothing(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        await _workspace(runtime, base, 1, BASE_FILES)
        consumer = await _workspace(runtime, base, 2, BASE_FILES)
        await _capture(client, base, "handoff", phase=1)
        refused = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert refused["error"]["code"] == "invalid_state"
        assert "scope" in refused["error"]["message"]
        assert "handoff" in refused["error"]["next_action"]
        assert (consumer / "src" / "a.py").read_bytes() == b"one\n"
        assert _pull_rows(runtime) == []


@pytest.mark.asyncio
async def test_pull_refreshes_an_earlier_pull_and_keeps_one_row(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        producer = await _workspace(runtime, base, 1, BASE_FILES)
        consumer = await _workspace(runtime, base, 2, BASE_FILES)
        await _capture(client, base, "handoff", phase=1, source="workspace")
        first = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert first["written"] == []
        (producer / "src" / "a.py").write_bytes(b"two\n")
        second = (await _capture(client, base, "handoff", phase=1, source="workspace"))["checkpoint"]
        again = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert again["written"] == ["src/a.py"]
        assert (consumer / "src" / "a.py").read_bytes() == b"two\n"
        assert _pull_rows(runtime) == [(2, 1, second["id"])]


@pytest.mark.asyncio
async def test_pull_refuses_a_producer_that_is_not_a_dependency(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        for phase in (1, 2, 3):
            await _workspace(runtime, base, phase, BASE_FILES)
        await _capture(client, base, "handoff", phase=3, source="workspace")
        await _capture(client, base, "handoff", phase=2, source="workspace")
        for consumer, producer in ((2, 3), (1, 2), (3, 1)):
            refused = await _call(client, "checkpoint", _pull(base, phase=consumer, from_phase=producer))
            assert refused["error"]["code"] == "invalid_request"
            assert f"Phase {producer} is not a dependency of phase {consumer}" in refused["error"]["message"]
        assert _pull_rows(runtime) == []


@pytest.mark.asyncio
async def test_pull_refuses_a_consumer_without_a_workspace(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        await _workspace(runtime, base, 1, BASE_FILES)
        await _capture(client, base, "handoff", phase=1, source="workspace")
        refused = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert refused["error"]["code"] == "invalid_state"
        assert "Phase 2 has no workspace" in refused["error"]["message"]
        assert _pull_rows(runtime) == []


@pytest.mark.asyncio
async def test_pull_refuses_a_producer_without_a_handoff_checkpoint(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        await _workspace(runtime, base, 1, BASE_FILES)
        consumer = await _workspace(runtime, base, 2, BASE_FILES)
        await _capture(client, base, "candidate", phase=1, source="workspace")
        await _capture(client, base, "handoff", phase=None)
        refused = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert refused["error"]["code"] == "invalid_state"
        assert "Phase 1 has no handoff checkpoint" in refused["error"]["message"]
        assert (consumer / "src" / "a.py").read_bytes() == b"one\n"
        assert _pull_rows(runtime) == []


@pytest.mark.asyncio
async def test_pull_needs_both_phases_and_a_known_producer(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        base = await _board(client, project)
        for arguments in (_pull(base, phase=None, from_phase=1), _pull(base, phase=2, from_phase=None)):
            refused = await _call(client, "checkpoint", arguments)
            assert refused["error"]["code"] == "invalid_request"
            assert "op=pull needs phase and from_phase" in refused["error"]["message"]
        unknown = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=9))
        assert unknown["error"]["code"] == "invalid_request"
        assert "Phase 9 does not exist" in unknown["error"]["message"]


@pytest.mark.asyncio
async def test_pull_that_hits_a_conflict_returns_invalid_state_and_records_nothing(tmp_path, monkeypatch):
    project = _tree(tmp_path / "project", BASE_FILES)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        producer = await _workspace(runtime, base, 1, BASE_FILES)
        consumer = await _workspace(runtime, base, 2, BASE_FILES)
        (producer / "src" / "a.py").write_bytes(b"two\n")
        await _capture(client, base, "handoff", phase=1, source="workspace")
        # A secret file is outside every capture, so the pull may not delete it to write src/a.py.
        (consumer / "src" / "a.py").unlink()
        _tree(consumer / "src" / "a.py", {".env": b"TOKEN=keep\n"})
        refused = await _call(client, "checkpoint", _pull(base, phase=2, from_phase=1))
        assert refused["error"]["code"] == "invalid_state"
        assert "in the way" in refused["error"]["message"]
        assert "pull" in refused["error"]["next_action"]
        assert (consumer / "src" / "a.py" / ".env").read_bytes() == b"TOKEN=keep\n"
        assert _pull_rows(runtime) == []


# Task 3: the restore guard counts checkout jobs only


async def _submit_blocking(client, project: Path, prompt: str) -> str:
    return (await _call(client, "submit", {"path": str(project), "agent": "advise", "prompt": prompt}))["job"]["id"]


def _bind_to_workspace(runtime, job_id: str, root: Path) -> None:
    with runtime.database._connection:
        runtime.database._connection.execute("UPDATE jobs SET workspace_root=? WHERE id=?", (str(root), job_id))


async def _finish(client, job_ids: list[str]) -> None:
    for job_id in job_ids:
        await _call(client, "cancel", {"job_id": job_id})
    await _call(client, "wait", {"job_ids": job_ids, "timeout_s": 10})


async def _two_checkpoints(client, base: dict, project: Path) -> tuple[dict, dict]:
    start = (await _capture(client, base, "base", phase=None))["checkpoint"]
    (project / "README.md").write_text("changed\n", encoding="utf-8")
    end = (await _capture(client, base, "candidate", phase=None))["checkpoint"]
    return start, end


@pytest.mark.asyncio
async def test_restore_into_the_checkout_succeeds_while_a_workspace_job_runs(tmp_path, monkeypatch):
    project = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        start, end = await _two_checkpoints(client, base, project)
        runtime.drivers = BlockingDrivers()
        job_id = await _submit_blocking(client, project, "work in a workspace")
        await asyncio.wait_for(runtime.drivers.started.wait(), timeout=10)
        _bind_to_workspace(runtime, job_id, tmp_path / "ws")
        restored = await _call(client, "checkpoint", {**base, "op": "restore", "target": start["id"], "expected": end["id"]})
        assert restored["written"] == ["README.md"]
        assert (project / "README.md").read_text(encoding="utf-8") == "baseline\n"
        await _finish(client, [job_id])


@pytest.mark.asyncio
async def test_restore_into_the_checkout_is_refused_while_a_checkout_job_runs_beside_a_workspace_job(tmp_path, monkeypatch):
    project = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, project)
        start, end = await _two_checkpoints(client, base, project)
        runtime.drivers = BlockingDrivers()
        workspace_job = await _submit_blocking(client, project, "work in a workspace")
        await asyncio.wait_for(runtime.drivers.started.wait(), timeout=10)
        checkout_job = await _submit_blocking(client, project, "work in the checkout")
        _bind_to_workspace(runtime, workspace_job, tmp_path / "ws")
        refused = await _call(client, "checkpoint", {**base, "op": "restore", "target": start["id"], "expected": end["id"]})
        assert refused["error"]["code"] == "invalid_state"
        assert "checkout job" in refused["error"]["message"]
        assert (project / "README.md").read_text(encoding="utf-8") == "changed\n"
        await _finish(client, [workspace_job, checkout_job])
        restored = await _call(client, "checkpoint", {**base, "op": "restore", "target": start["id"], "expected": end["id"]})
        assert restored["written"] == ["README.md"]
