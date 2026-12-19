"""SshExecutor: the coding_agent_cli Executor that runs launches on the project host."""

from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest
from coding_agent_cli import ExecSpec

from refract.config.models import RemoteHostConfig
from refract.remote.executor import SshExecutor
from refract.remote.probe import ProbeCache
from refract.remote.transport import RemoteError
from tests.launchers import install_launcher


@pytest.fixture
def remote(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> RemoteHostConfig:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    return RemoteHostConfig("example", base_dir=str(tmp_path / "remote-base"))


def spec(tmp: Path, argv: tuple[str, ...], read_back: tuple[Path, ...] = ()) -> ExecSpec:
    return ExecSpec(argv=argv, stdin=b"prompt", env={"X": "value"}, cwd=Path("ignored"), tmp=tmp,
                    read_back=read_back, timeout_s=30, idle_timeout_s=None, max_line_bytes=1 << 20)


@pytest.mark.asyncio
async def test_run_maps_tmp_files_argv_and_read_back(remote, tmp_path):
    tmp = tmp_path / "tmp"
    tmp.mkdir()
    (tmp / "in.txt").write_text("from-file", encoding="utf-8")
    script = (
        "import os,sys,pathlib;"
        "print(sys.stdin.read(), os.environ['X'], pathlib.Path(sys.argv[1]).read_text(), flush=True);"
        "pathlib.Path(sys.argv[2]).write_text('back')"
    )
    executor = SshExecutor(remote, "attempt-1", str(tmp_path), probes=ProbeCache())
    lines: list[tuple[str, str]] = []

    async def on_line(stream, text):
        lines.append((stream, text))

    outcome = await executor.run(
        spec(tmp, (sys.executable, "-c", script, str(tmp / "in.txt"), str(tmp / "out.txt")), (tmp / "out.txt",)),
        on_line, cancel=None, on_spawn=None,
    )
    assert outcome.stop_cause == "exited"
    assert outcome.returncode == 0
    assert ("stdout", "prompt value from-file") in lines
    assert outcome.read_back == {tmp / "out.txt": b"back"}
    assert executor.started
    assert executor.failure is None


@pytest.mark.asyncio
async def test_which_reports_the_host_path_or_none(remote, tmp_path, monkeypatch):
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    script = tmp_path / "version.py"
    script.write_text("print('1.0')\n", encoding="utf-8")
    installed = install_launcher(fake_bin, "claude", script)
    monkeypatch.setenv("PATH", str(fake_bin) + os.pathsep + os.environ["PATH"])
    executor = SshExecutor(remote, "attempt-2", str(tmp_path), probes=ProbeCache())
    assert Path(await executor.which("claude", {})) == installed
    assert await executor.which("missing-refract-cli", {}) is None


@pytest.mark.asyncio
async def test_unreachable_host_fails_before_start(tmp_path, remote):
    executor = SshExecutor(RemoteHostConfig("unknown-host"), "attempt-3", str(tmp_path), probes=ProbeCache())

    async def on_line(stream, text):
        return None

    with pytest.raises(RemoteError):
        await executor.run(spec(tmp_path, (sys.executable, "-c", "pass")), on_line, cancel=None, on_spawn=None)
    assert not executor.started
    assert executor.failure is not None


@pytest.mark.asyncio
async def test_probe_cache_reports_a_reason_and_reuses_the_probe(remote, monkeypatch):
    calls: list[list[str]] = []
    from refract.remote import probe as probe_module

    original = probe_module.call

    async def counting(remote, op, control, *args, **kwargs):
        calls.append(list(control["backends"]))
        return await original(remote, op, control, *args, **kwargs)

    monkeypatch.setattr(probe_module, "call", counting)
    cache = ProbeCache()
    assert await cache.backend_available(remote, "missing-refract-cli") == (
        False, "missing-refract-cli is not on PATH on example")
    assert await cache.backend_available(remote, "missing-refract-cli") == (
        False, "missing-refract-cli is not on PATH on example")
    assert calls == [["missing-refract-cli"]]
