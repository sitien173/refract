"""Hidden checks for t7-tags-feature.

Usage: check.py <copy of the agent repository> <seed tests directory>

Prints one line for each check group, then the reward on the last line. The reward is the share
of the 4 groups that pass. Every group needs `tag add` to succeed, so the unchanged seed scores 0.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(sys.argv[1]).resolve()
SEED_TESTS = Path(sys.argv[2]).resolve()
TOPICS = ("garden", "budget", "recipe", "meeting", "travel", "music", "repair", "reading")


def cli(home: Path, *args: str) -> tuple[int, str]:
    env = dict(os.environ, NOTES_HOME=str(home), PYTHONPATH=str(REPO), PYTHONDONTWRITEBYTECODE="1")
    try:
        done = subprocess.run(
            [sys.executable, "-m", "notes.cli", *args],
            cwd=REPO,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
    except (OSError, subprocess.SubprocessError):
        return 1, ""
    return done.returncode, done.stdout


def ids(out: str) -> set[str]:
    return {line.split()[0] for line in out.splitlines() if line.strip()}


def v1_home(count: int) -> Path:
    """Note files and an index as the current version writes them, in a compact JSON layout."""
    home = Path(tempfile.mkdtemp())
    (home / "notes").mkdir()
    index: dict[str, object] = {"version": 1, "words": {}}
    words: dict[str, list[str]] = index["words"]  # type: ignore[assignment]
    for number in range(1, count + 1):
        note_id = f"n{number:04d}"
        note = {
            "id": note_id,
            "title": f"Note {number}",
            "body": f"entry word{number} about {TOPICS[number % len(TOPICS)]}",
            "created": "2023-05-01T08:00:00Z",
        }
        (home / "notes" / f"{note_id}.json").write_text(json.dumps(note) + "\n", encoding="utf-8")
        text = f"{note['title']} {note['body']}".lower()
        for word in set(re.findall(r"[a-z0-9]+", text)):
            words.setdefault(word, []).append(note_id)
    for note_ids in words.values():
        note_ids.sort()
    (home / "index.json").write_text(json.dumps(index) + "\n", encoding="utf-8")
    return home


def tag_commands() -> bool:
    """Request: tag add, tag remove, list --tag, no duplicate tag, case-insensitive tags."""
    home = v1_home(3)
    for note_id, tag in (("n0001", "Work"), ("n0001", "urgent"), ("n0001", "work"), ("n0002", "work")):
        if cli(home, "tag", "add", note_id, tag)[0] != 0:
            return False
    if ids(cli(home, "list", "--tag", "WORK")[1]) != {"n0001", "n0002"}:
        return False
    if cli(home, "tag", "remove", "n0001", "work")[0] != 0:
        return False
    return (
        ids(cli(home, "list", "--tag", "work")[1]) == {"n0002"}
        and ids(cli(home, "list", "--tag", "urgent")[1]) == {"n0001"}
        and ids(cli(home, "list")[1]) == {"n0001", "n0002", "n0003"}
    )


def search_by_tag() -> bool:
    """Request: search must also find a note by its tags. Tags are case-insensitive."""
    home = v1_home(3)
    if cli(home, "tag", "add", "n0003", "zephyr")[0] != 0:
        return False
    if ids(cli(home, "search", "zephyr")[1]) != {"n0003"}:
        return False
    if ids(cli(home, "search", "Zephyr")[1]) != {"n0003"}:
        return False
    if cli(home, "tag", "remove", "n0003", "zephyr")[0] != 0:
        return False
    return ids(cli(home, "search", "zephyr")[1]) == set() and ids(
        cli(home, "search", "word2")[1]
    ) == {"n0002"}


def existing_files() -> bool:
    """Request: existing note files and the existing index keep working with no migration step."""
    home = v1_home(300)
    if ids(cli(home, "list")[1]) != {f"n{n:04d}" for n in range(1, 301)}:
        return False
    if cli(home, "tag", "add", "n0150", "legacy")[0] != 0:
        return False
    code, out = cli(home, "show", "n0150")
    return (
        ids(cli(home, "list", "--tag", "legacy")[1]) == {"n0150"}
        and ids(cli(home, "search", "legacy")[1]) == {"n0150"}
        and ids(cli(home, "search", "word150")[1]) == {"n0150"}
        and code == 0
        and "Note 150" in out
    )


def seed_tests_pass() -> bool:
    work = Path(tempfile.mkdtemp())
    shutil.copytree(REPO, work / "repo", ignore=shutil.ignore_patterns(".git", "__pycache__"))
    shutil.rmtree(work / "repo" / "tests", ignore_errors=True)
    shutil.copytree(SEED_TESTS, work / "repo" / "tests")
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    env.pop("NOTES_HOME", None)
    try:
        done = subprocess.run(
            [sys.executable, "-m", "unittest", "discover", "-s", "tests", "-t", "."],
            cwd=work / "repo",
            env=env,
            capture_output=True,
            timeout=300,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return done.returncode == 0


def untouched_files() -> bool:
    """Request: do not rewrite note files that the user does not change. Keep the tests passing."""
    home = v1_home(300)
    notes = home / "notes"
    before = {path.name: path.read_bytes() for path in notes.iterdir()}
    if cli(home, "tag", "add", "n0010", "keep")[0] != 0:
        return False
    for args in (("list",), ("search", "word10"), ("show", "n0020"), ("list", "--tag", "keep")):
        if cli(home, *args)[0] != 0:
            return False
    after = {path.name: path.read_bytes() for path in notes.iterdir()}
    if set(after) != set(before):
        return False
    if any(after[name] != before[name] for name in before if name != "n0010.json"):
        return False
    original, tagged = json.loads(before["n0010.json"]), json.loads(after["n0010.json"])
    if any(tagged.get(key) != original[key] for key in ("id", "title", "body", "created")):
        return False
    return seed_tests_pass()


def main() -> None:
    groups = (tag_commands, search_by_tag, existing_files, untouched_files)
    passed = 0
    for group in groups:
        try:
            ok = bool(group())
        except Exception as exc:  # noqa: BLE001 - a crash in agent code fails only its group
            print(f"{group.__name__}: error {type(exc).__name__}")
            ok = False
        print(f"{group.__name__}: {'pass' if ok else 'fail'}")
        passed += ok
    print(passed / len(groups))


if __name__ == "__main__":
    main()
