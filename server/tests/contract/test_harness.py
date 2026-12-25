"""Tests for the REFRACT_BIN launcher of tests/harness.py and the literals that replace refract constants."""

from __future__ import annotations

import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import get_args

import pytest

from tests import harness
from tests.contract.conftest import (
    SERVER_DIR,
    ContractDaemon,
    _install_refract_launcher,
    doctor_command,
)
from tests.perf.measure import descendants, process_table


def test_refract_command_is_the_python_launcher_when_refract_bin_is_unset(monkeypatch) -> None:
    monkeypatch.delenv("REFRACT_BIN", raising=False)
    command = harness.refract_command()
    assert command[:2] == [sys.executable, "-c"]
    assert "refract.cli" in command[2]
    assert doctor_command() == [*command, "doctor"]


def test_refract_command_runs_the_binary_named_by_refract_bin(monkeypatch, tmp_path: Path) -> None:
    binary = tmp_path / ("refract-rs.exe" if sys.platform == "win32" else "refract-rs")
    binary.write_bytes(b"")
    binary.chmod(0o755)
    monkeypatch.setenv("REFRACT_BIN", str(binary))
    assert harness.refract_command() == [str(binary)]
    assert doctor_command() == [str(binary), "doctor"]


@pytest.mark.skipif(sys.platform != "win32", reason="the .exe suffix is a Windows rule")
def test_refract_command_adds_exe_on_windows_when_missing(monkeypatch, tmp_path: Path) -> None:
    binary = tmp_path / "refract-rs.exe"
    binary.write_bytes(b"")
    monkeypatch.setenv("REFRACT_BIN", str(tmp_path / "refract-rs"))
    assert harness.refract_command() == [str(binary)]


def test_missing_refract_bin_fails_the_daemon_start_and_names_refract_bin(monkeypatch, tmp_path: Path) -> None:
    monkeypatch.setenv("REFRACT_BIN", str(tmp_path / "no-such-refract"))
    daemon = ContractDaemon(tmp_path)
    with pytest.raises(RuntimeError, match="REFRACT_BIN"):
        daemon.start()
    assert daemon.process is None


def _run_literal_test(env_update: dict[str, str]) -> str:
    env = {key: value for key, value in os.environ.items() if key != "REFRACT_BIN"}
    env.update(env_update)
    result = subprocess.run(
        [
            sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p", "no:xdist",
            f"{Path(__file__)}::test_literals_equal_the_refract_constants",
        ],
        cwd=SERVER_DIR, env=env, capture_output=True, text=True, timeout=120, check=False,
    )
    return result.stdout


def test_python_only_tests_run_without_refract_bin_and_skip_with_it(tmp_path: Path) -> None:
    with ThreadPoolExecutor(max_workers=2) as pool:
        unset = pool.submit(_run_literal_test, {})
        set_ = pool.submit(_run_literal_test, {"REFRACT_BIN": str(tmp_path / "other-server")})
        assert re.search(r"\b1 passed\b", unset.result())
        assert re.search(r"\b1 skipped\b", set_.result())


@pytest.mark.python_only
def test_literals_equal_the_refract_constants() -> None:
    from refract import models
    from refract.api.mcp.responses import MAX_RESPONSE_BYTES
    from refract.store import boards, schema

    assert harness.MAX_RESPONSE_BYTES == MAX_RESPONSE_BYTES
    assert harness.MAX_POST_BYTES == boards.MAX_POST_BYTES
    assert harness.SCHEMA_VERSION == schema.SCHEMA_VERSION
    assert harness.JOB_STATES == get_args(models.JobState)
    assert harness.ERROR_CODES == get_args(models.ERROR_CODES)


def test_descendants_skip_a_process_that_is_older_than_its_parent() -> None:
    # Process 20 has the ID of the dead parent of process 30, which an unrelated program started earlier.
    table = {10: (1, "root"), 20: (10, "worker"), 21: (20, "tool"), 30: (20, "unrelated"), 31: (30, "unrelated")}
    created = {10: 100, 20: 110, 21: 120, 30: 50, 31: 130}
    assert descendants(10, table, created.get) == [20, 21]
    del created[21]
    assert descendants(10, table, created.get) == [20]


def test_descendants_find_a_real_grandchild() -> None:
    code = "import subprocess, sys; subprocess.run([sys.executable, '-c', 'print(1, flush=True); input()'])"
    process = subprocess.Popen([sys.executable, "-c", code], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        assert process.stdout is not None and process.stdout.readline().strip() == b"1"
        assert descendants(process.pid, process_table())
        assert process.pid not in descendants(process.pid, process_table())
    finally:
        process.communicate(b"\n", timeout=30)


def test_a_restart_keeps_the_launcher_of_the_same_binary(tmp_path: Path) -> None:
    binary, bin_dir = tmp_path / "server", tmp_path / "bin"
    bin_dir.mkdir()
    binary.write_bytes(b"one")
    _install_refract_launcher(bin_dir, str(binary))
    [link] = bin_dir.iterdir()
    before = link.stat()
    _install_refract_launcher(bin_dir, str(binary))
    assert (link.stat().st_ino, link.stat().st_mtime_ns) == (before.st_ino, before.st_mtime_ns)
    other = tmp_path / "other"
    other.write_bytes(b"another")
    _install_refract_launcher(bin_dir, str(other))
    assert link.read_bytes() == b"another"
