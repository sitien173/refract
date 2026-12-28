"""Black-box tests for refract memory add, show, search, supersede, and summary."""

from __future__ import annotations

import os
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path

import pytest

from tests.harness import process_group_kwargs, refract_command


@dataclass
class Result:
    code: int
    out: str
    err: str


def run_memory(project: Path, *args: str, stdin: str = "", job_id: str | None = None) -> Result:
    env = {key: value for key, value in os.environ.items() if key != "REFRACT_JOB_ID"}
    if job_id is not None:
        env["REFRACT_JOB_ID"] = job_id
    done = subprocess.run(
        [*refract_command(), "memory", *args, "--path", str(project)],
        input=stdin.encode("utf-8"),
        capture_output=True,
        env=env,
        timeout=60,
        check=False,
        **process_group_kwargs(),
    )
    return Result(done.returncode, done.stdout.decode("utf-8"), done.stderr.decode("utf-8"))


def add(project: Path, title: str, *extra: str, tier: str = "project", confidence: str = "stated") -> str:
    result = run_memory(
        project, "add", "--tier", tier, "--kind", "style", "--confidence", confidence, "--title", title, *extra,
        stdin="Because it is easier to read.\n",
    )
    assert result.code == 0, result.err
    match = re.fullmatch(r"Remembered (M-[0-9a-f]{4}): (.*)\n", result.out)
    assert match and match[2] == title, result.out
    return match[1]


def memory_files() -> list[Path]:
    store = Path(os.environ["REFRACT_HOME"]) / "memory"
    return sorted(path for path in store.rglob("*.md")) if store.exists() else []


@pytest.fixture
def project(tmp_path: Path) -> Path:
    directory = tmp_path / "project"
    directory.mkdir()
    return directory


def test_an_added_entry_can_be_shown_and_searched(project):
    entry = add(project, "Prefer flat test files")
    shown = run_memory(project, "show", entry)
    assert shown.code == 0, shown.err
    assert shown.out.startswith(f"{entry}: Prefer flat test files\nTier: project\n")
    assert shown.out.endswith("\nBecause it is easier to read.\n")
    found = run_memory(project, "search", "FLAT test")
    assert (found.code, found.out) == (0, f"{entry} project stated Prefer flat test files\n")
    assert run_memory(project, "search", "flat", "files").out == found.out
    assert run_memory(project, "search", "absent").out == ""
    assert run_memory(project, "search", "flat", "--tier", "global").out == ""
    assert not any(project.iterdir()), "memory must stay out of the project"


def test_a_non_ascii_title_keeps_its_bytes(project):
    title = "Écrire les tests à plat — 日本語"
    entry = add(project, title, tier="global")
    assert run_memory(project, "show", entry).out.startswith(f"{entry}: {title}\n")
    assert f"{entry}: {title}\n" in run_memory(project, "summary").out


def test_supersede_moves_an_entry_to_the_history(project):
    old = add(project, "Use tabs")
    new = add(project, "Use spaces", "--supersedes", old)
    active, history = (next(path for path in memory_files() if path.name == name) for name in ("memory.md", "history.md"))
    assert f"## {old}:" not in active.read_text(encoding="utf-8")
    assert f"## {old}: Use tabs" in history.read_text(encoding="utf-8")
    assert f"- Superseded by: {new}" in history.read_text(encoding="utf-8")

    retired = run_memory(project, "supersede", new)
    assert (retired.code, retired.out) == (0, ""), retired.err
    assert f"## {new}: Use spaces" in history.read_text(encoding="utf-8")
    assert "Status: superseded" in run_memory(project, "show", new).out
    for command in (["supersede", new], ["show", "M-zzzz"]):
        assert run_memory(project, *command).code == 1, command


def test_summary_stays_in_its_byte_budget_and_skips_inferred_entries(project):
    assert run_memory(project, "summary").out == ""
    for number in range(8):
        add(project, f"Rule {number} " + "é" * 60)
    add(project, "A guess", confidence="inferred")
    full = run_memory(project, "summary")
    assert full.code == 0 and "Rule 0" in full.out, full.err
    assert "A guess" not in full.out and "easier to read" not in full.out
    small = run_memory(project, "summary", "--max-bytes", "700")
    assert small.code == 0
    assert 0 < len(small.out.encode("utf-8")) <= 700 < len(full.out.encode("utf-8"))


def test_a_worker_reads_memory_and_cannot_write_it(project):
    entry = add(project, "Keep it small")
    before = [path.read_bytes() for path in memory_files()]
    for command in (
        ["add", "--tier", "project", "--kind", "style", "--confidence", "stated", "--title", "Mine"],
        ["supersede", entry],
    ):
        refused = run_memory(project, *command, job_id="job-1")
        assert refused.code == 1 and "Coordinator" in refused.err, command
    assert [path.read_bytes() for path in memory_files()] == before
    for command in (["search", "small"], ["show", entry], ["summary"]):
        allowed = run_memory(project, *command, job_id="job-1")
        assert allowed.code == 0 and entry in allowed.out, command


def test_supersede_needs_a_tier_for_an_id_that_both_tiers_hold(project):
    entry = add(project, "In the project")
    store = Path(os.environ["REFRACT_HOME"]) / "memory"
    (store / "global").mkdir(parents=True)
    (store / "global" / "memory.md").write_text(f"## {entry}: For every project\n", encoding="utf-8")
    refused = run_memory(project, "supersede", entry)
    assert refused.code == 1 and "--tier" in refused.err, refused.err
    retired = run_memory(project, "supersede", entry, "--tier", "global")
    assert retired.code == 0, retired.err
    assert "Tier: project\nKind: style\nStatus: active\n" in run_memory(project, "show", entry).out
    assert f"{entry}: For every project\nTier: global\n" in run_memory(project, "show", entry, "--tier", "global").out


def test_a_broken_repository_keeps_only_the_global_tier(project):
    add(project, "For every project", tier="global")
    (project / ".git").write_text("gitdir: nowhere\n", encoding="utf-8")
    refused = run_memory(
        project, "add", "--tier", "project", "--kind", "style", "--confidence", "stated", "--title", "Mine",
    )
    assert refused.code == 1 and "cannot identify the project" in refused.err, refused.err
    assert run_memory(project, "search", "every").code == 1
    assert run_memory(project, "search", "every", "--tier", "global").code == 0
    summary = run_memory(project, "summary")
    assert summary.code == 0 and "For every project" in summary.out, summary.err
    assert "Project memory is unavailable" in summary.out
    assert "warning: " in summary.err
    added = add(project, "Another", tier="global")
    assert run_memory(project, "show", added).code == 1
    shown = run_memory(project, "show", added, "--tier", "global")
    assert shown.code == 0 and shown.out.startswith(f"{added}: Another\nTier: global\n"), shown.err
    assert run_memory(project, "supersede", added, "--tier", "global").code == 0


def test_an_unreadable_section_is_named_on_standard_error(project):
    add(project, "Readable")
    active = next(path for path in memory_files() if path.name == "memory.md")
    with active.open("a", encoding="utf-8") as stream:
        stream.write("## Odd one\n\n- Kind: rule\n")
    result = run_memory(project, "search", "readable")
    assert result.code == 0 and "Readable" in result.out
    assert result.err.count("warning: ") == 1
    assert "Odd one" in result.err and str(active) in result.err


def test_a_secret_shaped_value_is_refused_and_not_printed(project):
    secret = "gh" + "p_" + "x" * 12
    result = run_memory(
        project, "add", "--tier", "project", "--kind", "style", "--confidence", "stated", "--title", "Deploy key",
        stdin=f"The value is {secret}\n",
    )
    assert result.code == 1
    assert "token prefix" in result.err
    assert secret not in result.out + result.err
    assert memory_files() == []
