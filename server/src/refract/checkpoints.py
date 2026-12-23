"""Content-addressed project checkpoints: capture a tree, diff two captures, and restore paths with a safety check."""

from __future__ import annotations

import difflib
import fnmatch
import hashlib
import json
import os
import stat
import subprocess
import sys
import tempfile
from collections.abc import Callable, Iterable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any, Literal

from refract.runner.projects import git_toplevel

DEFAULT_EXCLUDES = (
    ".git", ".hg", ".svn", "node_modules", ".venv", "venv", "__pycache__", ".pytest_cache", ".mypy_cache",
    ".ruff_cache", ".tox", "dist", "build", "target", ".next", ".turbo", ".refract",
)
SECRET_PATTERNS = (
    ".env", ".env.*", "*.pem", "*.key", "id_rsa*", "id_ed25519*", "*.p12", "*.pfx", ".npmrc", ".pypirc", ".netrc",
)
# File systems that ignore case by default; claims and pulls compare paths in lower case there.
CASEFOLD_PATHS = sys.platform in ("win32", "darwin")
LINK_MODE = 0o120000
_CHUNK = 1024 * 1024
_MANIFEST_VERSION = 1


@dataclass(frozen=True)
class CheckpointPolicy:
    max_bytes: int
    max_file_bytes: int
    exclude: tuple[str, ...]
    patch_exclude: tuple[str, ...] = ()


@dataclass(frozen=True)
class Capture:
    manifest_sha: str
    files: int
    bytes: int
    excluded: int


@dataclass(frozen=True)
class ChangedPath:
    path: str
    status: Literal["added", "modified", "deleted"]
    binary: bool
    patch_excluded: bool = False


@dataclass(frozen=True)
class DiffResult:
    changed: tuple[ChangedPath, ...]
    patch: str


class CheckpointError(Exception):
    """Base class for checkpoint failures."""


class CheckpointTooLarge(CheckpointError):
    def __init__(self, total: int, limit: int, largest: list[tuple[str, int]]) -> None:
        super().__init__(f"Capture needs {total} bytes, above max_bytes {limit}.")
        self.total = total
        self.limit = limit
        self.largest = largest


class CheckpointConflict(CheckpointError):
    def __init__(self, paths: list[str], reason: str) -> None:
        super().__init__(f"{reason}: {', '.join(paths)}")
        self.paths = paths
        self.reason = reason


class CheckpointMissing(CheckpointError):
    """A manifest or object is not in the store."""


# Paths and patterns


def safe_relative(path: str) -> str:
    """Return a POSIX relative path inside the root, or raise ValueError."""
    pure = PurePosixPath(path.replace("\\", "/"))
    if not path or pure.is_absolute() or ".." in pure.parts or ":" in pure.parts[0]:
        raise ValueError(f"unsafe checkpoint path {path!r}")
    return pure.as_posix()


def _segments(path: str) -> list[str]:
    return path.split("/")


def _is_secret(path: str) -> bool:
    name = _segments(path)[-1].casefold()
    return any(fnmatch.fnmatchcase(name, pattern) for pattern in SECRET_PATTERNS)


def _matches_exclude(path: str, patterns: Sequence[str]) -> bool:
    parts = _segments(path)
    for raw in patterns:
        pattern = raw.strip().replace("\\", "/")
        pattern = pattern.removeprefix("./")
        if pattern.endswith("/"):
            directory = pattern.rstrip("/")
            if "/" in directory:
                if path.startswith(directory + "/"):
                    return True
            elif directory in parts[:-1] or any(fnmatch.fnmatchcase(part, directory) for part in parts[:-1]):
                return True
        elif fnmatch.fnmatchcase(path, pattern) or ("/" not in pattern and any(fnmatch.fnmatchcase(part, pattern) for part in parts)):
            return True
    return False


def _folder(casefold: bool) -> Callable[[str], str]:
    return str.casefold if casefold else str


def _covered(path: str, filters: Sequence[str] | None, *, casefold: bool = False) -> bool:
    if filters is None:
        return True
    fold = _folder(casefold)
    for item in filters:
        key = fold(safe_relative(item).rstrip("/"))
        if fold(path) == key or fold(path).startswith(key + "/"):
            return True
    return False


# Store


def _objects(store: Path) -> Path:
    return store / "objects"


def _object_path(store: Path, sha: str) -> Path:
    return _objects(store) / sha[:2] / sha


def _ensure_store(store: Path) -> None:
    store.mkdir(parents=True, exist_ok=True)
    if os.name != "nt":
        os.chmod(store, 0o700)
    _objects(store).mkdir(exist_ok=True)


def _write_object_bytes(store: Path, data: bytes) -> str:
    sha = hashlib.sha256(data).hexdigest()
    target = _object_path(store, sha)
    if not target.exists():
        target.parent.mkdir(parents=True, exist_ok=True)
        fd, temp = tempfile.mkstemp(dir=target.parent, prefix=".tmp-")
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        os.replace(temp, target)
    return sha


def _hash_file(path: Path, store: Path | None) -> str:
    """Hash a file in chunks; with a store, also copy it into the store under its hash."""
    digest = hashlib.sha256()
    if store is None:
        with path.open("rb") as handle:
            while chunk := handle.read(_CHUNK):
                digest.update(chunk)
        return digest.hexdigest()
    staging = _objects(store) / ".staging"
    staging.mkdir(parents=True, exist_ok=True)
    fd, temp = tempfile.mkstemp(dir=staging, prefix=".tmp-")
    try:
        with os.fdopen(fd, "wb") as out, path.open("rb") as handle:
            while chunk := handle.read(_CHUNK):
                digest.update(chunk)
                out.write(chunk)
        sha = digest.hexdigest()
        target = _object_path(store, sha)
        if target.exists():
            os.unlink(temp)
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            os.replace(temp, target)
        return sha
    except BaseException:
        if os.path.exists(temp):
            os.unlink(temp)
        raise


def read_object(store: Path, sha: str) -> bytes:
    try:
        return _object_path(store, sha).read_bytes()
    except FileNotFoundError as exc:
        raise CheckpointMissing(f"object {sha} is not in the store") from exc


def load_manifest(store: Path, sha: str) -> dict[str, dict[str, Any]]:
    """Return the entries of a manifest by path."""
    data = json.loads(read_object(store, sha))
    entries = {}
    for entry in data["entries"]:
        entries[safe_relative(entry["path"])] = entry
    return entries


# Capture


def _git_files(root: Path) -> list[str] | None:
    top = git_toplevel(root)
    if top is None or top != root.resolve():
        return None
    completed = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        capture_output=True, timeout=120, check=True,
    )
    return sorted({item.decode("utf-8", "surrogateescape") for item in completed.stdout.split(b"\0") if item})


def _kept_excluded_dirs(base_paths: Iterable[str]) -> frozenset[str]:
    """The default-excluded directories that hold a base path: every prefix of a path whose last name is excluded."""
    kept: set[str] = set()
    for path in base_paths:
        parts = _segments(path)[:-1]
        kept.update("/".join(parts[: index + 1]) for index, name in enumerate(parts) if name in DEFAULT_EXCLUDES)
    return frozenset(kept)


def _walk_files(
    root: Path, excluded: list[int], kept_dirs: frozenset[str] = frozenset(), *, prefix: str = "",
    fold: Callable[[str], str] = str,
) -> Iterator[str]:
    """Yield the files under root, relative to root; prefix is the path of root below the project root, for kept_dirs."""
    for directory, dirnames, filenames in os.walk(root, followlinks=False):
        relative_dir = Path(directory).relative_to(root).as_posix()
        kept = []
        for name in dirnames:
            full = Path(directory) / name
            below = name if relative_dir == "." else f"{relative_dir}/{name}"
            if full.is_symlink():
                filenames.append(name)
            elif name in DEFAULT_EXCLUDES and fold(f"{prefix}/{below}" if prefix else below) not in kept_dirs:
                excluded[0] += 1
            else:
                kept.append(name)
        dirnames[:] = kept
        for name in filenames:
            yield name if relative_dir == "." else f"{relative_dir}/{name}"


def _candidates(root: Path, store: Path, kept_dirs: frozenset[str]) -> tuple[list[str], int]:
    excluded = [0]
    files = _git_files(root)
    paths = list(_walk_files(root, excluded, kept_dirs)) if files is None else files
    try:
        store_prefix = store.resolve().relative_to(root.resolve()).as_posix()
    except ValueError:
        store_prefix = None
    result = []
    for path in paths:
        if store_prefix and (path == store_prefix or path.startswith(store_prefix + "/")):
            continue
        result.append(path)
    return result, excluded[0]


def _cache_file(store: Path, cache_name: str) -> Path:
    if cache_name in ("", ".", "..") or "/" in cache_name or "\\" in cache_name:
        raise ValueError(f"unsafe stat cache name {cache_name!r}")
    return store / cache_name


def _load_stat_cache(cache_file: Path) -> dict[str, list[Any]]:
    try:
        data = json.loads(cache_file.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _save_stat_cache(cache_file: Path, cache: dict[str, list[Any]]) -> None:
    fd, temp = tempfile.mkstemp(dir=cache_file.parent, prefix=".stat-")
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(cache, handle)
    os.replace(temp, cache_file)


def _file_mode(info: os.stat_result) -> int:
    return 0o755 if os.name != "nt" and info.st_mode & 0o111 else 0o644


def _largest(sizes: dict[str, int]) -> list[tuple[str, int]]:
    totals: dict[str, int] = {}
    for path, size in sizes.items():
        parts = _segments(path)
        key = parts[0] + "/" if len(parts) > 1 else parts[0]
        totals[key] = totals.get(key, 0) + size
    return sorted(totals.items(), key=lambda item: (-item[1], item[0]))[:5]


def capture(
    root: Path, store: Path, policy: CheckpointPolicy, *, use_cache: bool = True, cache_name: str = "stat-cache.json",
    base_paths: Iterable[str] = (),
) -> Capture:
    """Store every included file of root and a manifest; return the manifest hash.

    A path under a symlinked or junction parent is skipped, so capture never reads outside root.
    Without use_cache, every file is hashed again. The stat cache is keyed by path only, so each root
    that shares one store needs its own cache_name.
    A root outside Git skips the default-excluded directories. A tracked file of a Git checkout can sit in one, so
    base_paths, the paths of the base a workspace was built from, keeps each such directory in the walk. Secrets and
    the exclude globs still apply there.
    """
    cache_file = _cache_file(store, cache_name)
    root = root.resolve()
    _ensure_store(store)
    paths, excluded = _candidates(root, store, _kept_excluded_dirs(base_paths))
    selected: list[tuple[str, os.stat_result]] = []
    linked: dict[str, bool] = {}
    for path in paths:
        relative = safe_relative(path)
        if _is_secret(relative) or _matches_exclude(relative, policy.exclude):
            excluded += 1
            continue
        if _link_parent(root, relative, linked) is not None:
            continue
        try:
            info = os.lstat(root / relative)
        except FileNotFoundError:
            continue
        if stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            selected.append((relative, info))
    sizes = {path: info.st_size for path, info in selected if stat.S_ISREG(info.st_mode)}
    total = sum(sizes.values())
    if total > policy.max_bytes:
        raise CheckpointTooLarge(total, policy.max_bytes, _largest(sizes))
    cache = _load_stat_cache(cache_file) if use_cache else {}
    fresh_cache: dict[str, list[Any]] = {}
    entries = []
    for path, info in selected:
        if stat.S_ISLNK(info.st_mode):
            entries.append({"path": path, "mode": LINK_MODE, "size": 0, "link": os.readlink(root / path)})
            continue
        stored = info.st_size <= policy.max_file_bytes
        cached = cache.get(path)
        sha = None
        if (
            isinstance(cached, list) and len(cached) == 4 and cached[0] == info.st_size and cached[1] == info.st_mtime_ns
            and cached[3] == stored and (not stored or _object_path(store, cached[2]).exists())
        ):
            sha = cached[2]
        if sha is None:
            sha = _hash_file(root / path, store if stored else None)
        fresh_cache[path] = [info.st_size, info.st_mtime_ns, sha, stored]
        entry: dict[str, Any] = {"path": path, "mode": _file_mode(info), "size": info.st_size, "sha256": sha}
        if not stored:
            entry["stored"] = False
        entries.append(entry)
    entries.sort(key=lambda item: item["path"])
    manifest = json.dumps({"version": _MANIFEST_VERSION, "entries": entries}, sort_keys=True, separators=(",", ":"))
    manifest_sha = _write_object_bytes(store, manifest.encode("utf-8"))
    _save_stat_cache(cache_file, fresh_cache)
    return Capture(manifest_sha=manifest_sha, files=len(entries), bytes=total, excluded=excluded)


# Diff


def _same(left: dict[str, Any] | None, right: dict[str, Any] | None) -> bool:
    if left is None or right is None:
        return left is right
    return (left.get("sha256"), left.get("link"), left["mode"]) == (right.get("sha256"), right.get("link"), right["mode"])


def _text(store: Path, entry: dict[str, Any] | None) -> list[str] | None:
    """Lines of a stored UTF-8 text entry; [] for a missing side; None for binary or unstored content."""
    if entry is None:
        return []
    if "link" in entry:
        return [f"link -> {entry['link']}\n"]
    if entry.get("stored") is False:
        return None
    data = read_object(store, entry["sha256"])
    if b"\0" in data:
        return None
    try:
        return data.decode("utf-8").splitlines(keepends=True)
    except UnicodeDecodeError:
        return None


def diff(
    store: Path, base_sha: str, target_sha: str, paths: Sequence[str] | None = None, patch_exclude: Sequence[str] = (),
    *, casefold: bool = False,
) -> DiffResult:
    """Compare two manifests. A path that matches `patch_exclude` stays in `changed` and has one marker line in the patch.

    With `casefold`, `paths` match in lower case, as claims do on a file system that ignores case.
    """
    base = load_manifest(store, base_sha)
    target = load_manifest(store, target_sha)
    changed: list[ChangedPath] = []
    chunks: list[str] = []
    for path in sorted(set(base) | set(target)):
        if not _covered(path, paths, casefold=casefold):
            continue
        old, new = base.get(path), target.get(path)
        if _same(old, new):
            continue
        status: Literal["added", "modified", "deleted"] = "added" if old is None else "deleted" if new is None else "modified"
        before, after = _text(store, old), _text(store, new)
        binary = before is None or after is None
        excluded = _matches_exclude(path, patch_exclude)
        changed.append(ChangedPath(path=path, status=status, binary=binary, patch_excluded=excluded))
        if excluded:
            chunks.append(f"Generated file a/{path} and b/{path} differ\n")
            continue
        if binary:
            chunks.append(f"Binary files a/{path} and b/{path} differ\n")
            continue
        assert before is not None and after is not None
        lines = list(difflib.unified_diff(
            before, after,
            fromfile="/dev/null" if old is None else f"a/{path}",
            tofile="/dev/null" if new is None else f"b/{path}",
        ))
        if not lines and old is not None and new is not None and old["mode"] != new["mode"]:
            lines = [f"mode change {old['mode']:o} => {new['mode']:o} {path}\n"]
        chunks.extend(line if line.endswith("\n") else line + "\n\\ No newline at end of file\n" for line in lines)
    return DiffResult(changed=tuple(changed), patch="".join(chunks))


# Restore


def _link_parent(root: Path, path: str, memo: dict[str, bool] | None = None) -> str | None:
    """Return the first parent directory of path that is a symlink or a junction."""
    parts = _segments(path)[:-1]
    for index in range(1, len(parts) + 1):
        parent = "/".join(parts[:index])
        linked = None if memo is None else memo.get(parent)
        if linked is None:
            full = root / parent
            linked = _is_link(full)
            if memo is not None:
                memo[parent] = linked
        if linked:
            return parent
    return None


def _is_junction(path: Path) -> bool:
    is_junction = getattr(os.path, "isjunction", None)
    return bool(is_junction and is_junction(path))


def _is_link(path: Path) -> bool:
    return path.is_symlink() or _is_junction(path)


def _blocked(
    root: Path, path: str, current: dict[str, dict[str, Any]], deletes: set[str], *, fold: Callable[[str], str] = str,
) -> bool:
    """True when an entry outside the current capture and the deletions sits at path or at a parent.

    current and deletes hold paths as fold gives them.
    """
    parts = _segments(path)
    for index in range(1, len(parts)):
        parent = "/".join(parts[:index])
        if fold(parent) not in deletes and os.path.lexists(root / parent) and not (root / parent).is_dir():
            return True
    full = root / path
    if fold(path) in current or not os.path.lexists(full):
        return False
    if _is_link(full) or not full.is_dir():
        return True
    for directory, dirnames, filenames in os.walk(full):
        for name in filenames + [name for name in dirnames if _is_link(Path(directory) / name)]:
            if fold((Path(directory) / name).relative_to(root).as_posix()) not in deletes:
                return True
    return False


def _remove_empty_tree(path: Path) -> None:
    for directory, _, _ in os.walk(path, topdown=False):
        os.rmdir(directory)


def _write_entry(store: Path, root: Path, path: str, entry: dict[str, Any]) -> None:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, temp = tempfile.mkstemp(dir=target.parent, prefix=".refract-restore-")
    os.close(fd)
    try:
        if "link" in entry:
            os.unlink(temp)
            os.symlink(entry["link"], temp)
        else:
            Path(temp).write_bytes(read_object(store, entry["sha256"]))
            if os.name != "nt":
                os.chmod(temp, entry["mode"])
        os.replace(temp, target)
    except BaseException:
        if os.path.lexists(temp):
            os.unlink(temp)
        raise


def restore(
    root: Path, store: Path, policy: CheckpointPolicy, *, target_sha: str, expected_sha: str,
    paths: Sequence[str] | None = None,
) -> tuple[Capture, list[str]]:
    """Make the selected paths match target_sha; refuse unless they match expected_sha now."""
    root = root.resolve()
    target = load_manifest(store, target_sha)
    expected = load_manifest(store, expected_sha)
    before = capture(root, store, policy, use_cache=False)
    current = load_manifest(store, before.manifest_sha)
    selected = sorted(path for path in set(target) | set(expected) | set(current) if _covered(path, paths))
    conflicts = [path for path in selected if not _same(current.get(path), expected.get(path))]
    if conflicts:
        raise CheckpointConflict(conflicts, "Paths changed since the expected checkpoint")
    work = [path for path in selected if not _same(current.get(path), target.get(path))]
    unavailable = [path for path in work if (target.get(path) or {}).get("stored") is False]
    if unavailable:
        raise CheckpointConflict(unavailable, "Files above max_file_bytes have no stored content")
    deletes = {path for path in work if path not in target}
    unsafe = [path for path in work if (parent := _link_parent(root, path)) is not None and parent not in deletes]
    if unsafe:
        raise CheckpointConflict(unsafe, "A parent directory is a symlink or a junction")
    blocked = [path for path in work if path in target and _blocked(root, path, current, deletes)]
    if blocked:
        raise CheckpointConflict(blocked, "Files outside the current capture are in the way")
    for path in sorted(deletes, reverse=True):
        os.unlink(root / path)
    for path in work:
        if path in target:
            if (root / path).is_dir() and not _is_link(root / path):
                _remove_empty_tree(root / path)
            _write_entry(store, root, path, target[path])
    return before, work


# Materialize and pull


def _refuse_unstored(entries: dict[str, dict[str, Any]], paths: Sequence[str]) -> None:
    unavailable = [path for path in paths if entries[path].get("stored") is False]
    if unavailable:
        raise CheckpointConflict(unavailable, "Files above max_file_bytes have no stored content")


def _nested(entries: dict[str, dict[str, Any]]) -> list[str]:
    """Entries that sit under another entry. A capture never lists such a pair."""
    return [
        path for path in sorted(entries)
        if any("/".join(_segments(path)[:count]) in entries for count in range(1, len(_segments(path))))
    ]


def materialize(store: Path, manifest_sha: str, dest: Path) -> int:
    """Write every entry of a manifest into dest, which must be missing or an empty directory; return the count."""
    entries = load_manifest(store, manifest_sha)
    if dest.is_symlink() or (dest.exists() and not dest.is_dir()):
        raise CheckpointConflict([str(dest)], "Destination is not a directory")
    if dest.exists() and any(dest.iterdir()):
        raise CheckpointConflict([str(dest)], "Destination directory is not empty")
    _refuse_unstored(entries, sorted(entries))
    nested = _nested(entries)
    if nested:
        raise CheckpointConflict(nested, "A manifest entry sits under another entry")
    dest.mkdir(parents=True, exist_ok=True)
    for path in sorted(entries):
        _write_entry(store, dest, path, entries[path])
    return len(entries)


def _is_captured(
    path: str, exclude: Sequence[str], kept_dirs: frozenset[str] = frozenset(), fold: Callable[[str], str] = str,
) -> bool:
    """True when a capture of a root outside Git lists this file path; kept_dirs are the default-excluded directories it walks."""
    parts = _segments(path)[:-1]
    skipped = any(
        name in DEFAULT_EXCLUDES and fold("/".join(parts[: index + 1])) not in kept_dirs for index, name in enumerate(parts)
    )
    return not (_is_secret(path) or _matches_exclude(path, exclude) or skipped)


def _present(
    root: Path, keys: Sequence[str], exclude: Sequence[str], kept_dirs: frozenset[str] = frozenset(),
    fold: Callable[[str], str] = str,
) -> set[str]:
    """The files and symlinks under the keys that a capture of root would list.

    A junction and everything below a junction or a symlinked directory stay out, so a pull never deletes outside root.
    """
    found: set[str] = set()
    for key in keys:
        start = root / key
        if not os.path.lexists(start) or _is_junction(start):
            continue
        if _is_link(start) or not start.is_dir():
            found.add(key)
            continue
        found.update(f"{key}/{name}" for name in _walk_files(start, [0], kept_dirs, prefix=key, fold=fold))
    linked: dict[str, bool] = {}
    return {
        path for path in found if _is_captured(path, exclude, kept_dirs, fold) and _link_parent(root, path, linked) is None
    }


def _current_entry(root: Path, path: str) -> dict[str, Any] | None:
    """The comparable entry of a file or link at path; None for a missing path, a directory, or a linked parent.

    A file where path has a parent directory also gives None, so a pull can replace that file with the directory.
    """
    if _link_parent(root, path) is not None:
        return None
    full = root / path
    try:
        info = os.lstat(full)
    except (FileNotFoundError, NotADirectoryError):
        return None
    if stat.S_ISLNK(info.st_mode):
        return {"mode": LINK_MODE, "link": os.readlink(full)}
    if not stat.S_ISREG(info.st_mode):
        return None
    return {"mode": _file_mode(info), "sha256": _hash_file(full, None)}


def pull_paths(
    store: Path, root: Path, manifest_sha: str, paths: Sequence[str], *, exclude: Sequence[str] = (),
    casefold: bool = CASEFOLD_PATHS, base_paths: Iterable[str] = (),
) -> list[str]:
    """Make the given paths of root match a manifest, deletes included; return the paths that changed.

    A file under the paths that a capture skips stays: secrets, default excludes, and the exclude globs.
    The pull writes only under root and refuses a symlinked or junction parent.
    base_paths, the paths of the base of a workspace, keeps each default-excluded directory that holds one of them, as
    capture does, so a pull deletes a base file that the producer removed there and replaces one that it changed.
    With casefold, the paths, the files present, and the manifest paths compare in lower case, as the claims do on a
    file system that ignores case. A present file whose folded path is in the manifest is never deleted, and the
    pull writes each file with the spelling of the manifest.
    """
    root = root.resolve()
    target = load_manifest(store, manifest_sha)
    fold = _folder(casefold)
    spelled: dict[str, str] = {}
    for item in sorted(paths):
        key = safe_relative(item).rstrip("/")
        spelled.setdefault(fold(key), key)
    keys = sorted(spelled.values())
    linked = [key for key in keys if _link_parent(root, key) is not None]
    if linked:
        raise CheckpointConflict(linked, "A parent directory is a symlink or a junction")
    kept_dirs = frozenset(fold(path) for path in _kept_excluded_dirs(base_paths))
    present = _present(root, keys, exclude, kept_dirs, fold)
    manifest_keys = {fold(path) for path in target}
    deletes = {path for path in present if fold(path) not in manifest_keys}
    deleted = {fold(path) for path in deletes}
    work = [
        path for path in sorted(target)
        if _covered(path, keys, casefold=casefold) and not _same(_current_entry(root, path), target[path])
    ]
    _refuse_unstored(target, work)
    unsafe = [path for path in work if (parent := _link_parent(root, path)) is not None and fold(parent) not in deleted]
    if unsafe:
        raise CheckpointConflict(unsafe, "A parent directory is a symlink or a junction")
    current = {fold(path): {} for path in present}
    # A path below a link that the pull deletes does not exist after the delete, so only the other paths can be blocked.
    blocked = [
        path for path in work if _link_parent(root, path) is None and _blocked(root, path, current, deleted, fold=fold)
    ]
    if blocked:
        raise CheckpointConflict(blocked, "Files outside the current capture are in the way")
    for path in sorted(deletes, reverse=True):
        os.unlink(root / path)
    for path in work:
        if (root / path).is_dir() and not _is_link(root / path):
            _remove_empty_tree(root / path)
        _write_entry(store, root, path, target[path])
    return sorted(deletes | set(work))
