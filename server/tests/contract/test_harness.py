"""Tests for the REFRACT_BIN launcher of tests/harness.py and the frozen constants it holds."""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

import pytest

from tests import harness
from tests.contract.conftest import (
    ContractDaemon,
    doctor_command,
)
from tests.launchers import install_refract_launcher
from tests.perf.measure import descendants, process_table


def test_refract_command_is_the_debug_build_when_refract_bin_is_unset(monkeypatch, tmp_path: Path) -> None:
    assert harness.DEFAULT_BIN.parts[-4:] == ("server-rs", "target", "debug", "refract")
    # CI builds only the release binary, so a stand-in takes the place of the debug build.
    binary = tmp_path / ("refract.exe" if sys.platform == "win32" else "refract")
    binary.write_bytes(b"")
    binary.chmod(0o755)
    monkeypatch.setattr(harness, "DEFAULT_BIN", tmp_path / "refract")
    monkeypatch.delenv("REFRACT_BIN", raising=False)
    command = harness.refract_command()
    assert command == [str(binary)]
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


def test_literals_equal_what_the_server_under_test_uses(daemon) -> None:
    [version] = daemon.query_db("PRAGMA user_version")
    assert version["user_version"] == harness.SCHEMA_VERSION
    [jobs] = daemon.query_db("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'jobs'")
    states = re.search(r"state\s+TEXT[^,]*?CHECK\s*\(\s*state\s+IN\s*\(([^)]*)\)", jobs["sql"])
    assert states is not None, jobs["sql"]
    assert set(re.findall(r"'(\w+)'", states.group(1))) == set(harness.JOB_STATES)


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
    install_refract_launcher(bin_dir, str(binary))
    [link] = bin_dir.iterdir()
    before = link.stat()
    install_refract_launcher(bin_dir, str(binary))
    assert (link.stat().st_ino, link.stat().st_mtime_ns) == (before.st_ino, before.st_mtime_ns)
    other = tmp_path / "other"
    other.write_bytes(b"another")
    install_refract_launcher(bin_dir, str(other))
    assert link.read_bytes() == b"another"
