import asyncio
import os
import subprocess
import sys
from io import BytesIO
from pathlib import Path
from typing import get_type_hints

import pytest

from refract.config.models import RemoteHostConfig
from refract.remote.transport import LOADER, RemoteError, call, encode_frame, ssh_argv
from tests.launchers import install_launcher


def test_framing_and_argv(monkeypatch):
    monkeypatch.setattr("refract.remote.transport.shutil.which", lambda name: "ssh")
    frame = encode_frame(b"abc")
    assert len(frame) > 3 and frame.endswith(b"abc")
    stream = BytesIO(frame)
    assert stream.read(int(stream.read(8))) == b"abc"
    assert LOADER and not any(c in LOADER for c in "$`%!\'\"")
    names = {"RemoteHostConfig": RemoteHostConfig}
    assert get_type_hints(call, localns=names)["remote"] is RemoteHostConfig
    assert get_type_hints(ssh_argv, localns=names)["remote"] is RemoteHostConfig
    argv = ssh_argv(RemoteHostConfig("host"), reverse_port=123)
    assert argv[1:] == ["-o", "BatchMode=yes", "-o", "LogLevel=INFO", "-o", "ExitOnForwardFailure=no",
                        "-R", "0:127.0.0.1:123", "host", "--", f'python3 -c "{LOADER}"']


@pytest.mark.asyncio
async def test_read_requires_git_root_and_limits_file_size(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    repo = tmp_path / "repo"
    repo.mkdir()
    await asyncio.to_thread(subprocess.run, ["git", "init", str(repo)], check=True, capture_output=True)
    sub = repo / "sub"
    sub.mkdir()
    (repo / "large").write_bytes(b"x" * (1024 * 1024 + 1))
    (repo / "limit").write_bytes(b"x" * (1024 * 1024))
    host = RemoteHostConfig("host")
    for root in (tmp_path, sub):
        with pytest.raises(RemoteError):
            await call(host, "read", {"root": str(root), "names": []}, timeout_s=10)
    result = await call(host, "read", {"root": str(repo), "names": ["limit"]}, timeout_s=10)
    assert len(result["files"]["limit"]) == 1398104
    with pytest.raises(RemoteError) as error:
        await call(host, "read", {"root": str(repo), "names": ["large"]}, timeout_s=10)
    assert error.value.code == "file_too_large"


@pytest.mark.asyncio
async def test_response_overflow_kills_ssh(monkeypatch):
    processes = []
    original = asyncio.create_subprocess_exec

    async def spawn(*args, **kwargs):
        process = await original(*args, **kwargs)
        processes.append(process)
        return process

    monkeypatch.setattr("refract.remote.transport.asyncio.create_subprocess_exec", spawn)
    monkeypatch.setattr("refract.remote.transport.ssh_argv", lambda remote: [
        sys.executable, "-c",
        "import sys,time; sys.stdout.buffer.write(b'99999999'); sys.stdout.buffer.flush(); time.sleep(30)",
    ])
    with pytest.raises(RemoteError) as error:
        await call(RemoteHostConfig("host"), "probe", {}, timeout_s=2)
    assert error.value.code == "response_too_large"
    assert processes[0].returncode is not None
    assert processes[0].returncode != 0


def test_transport_imports_in_a_fresh_process():
    completed = subprocess.run(
        [sys.executable, "-c", "import refract.remote.transport"], capture_output=True, text=True, check=False,
    )
    assert completed.returncode == 0, completed.stderr


@pytest.mark.asyncio
async def test_overflow_with_pending_pipe_data_does_not_hang(monkeypatch):
    monkeypatch.setattr("refract.remote.transport.ssh_argv", lambda remote: [
        sys.executable, "-c",
        (
            "import sys,time; sys.stdout.buffer.write(b'99999999' + bytes(4194304)); sys.stdout.buffer.flush();"
            " sys.stderr.buffer.write(bytes(4194304)); sys.stderr.buffer.flush(); time.sleep(30)"
        ),
    ])
    with pytest.raises(RemoteError) as error:
        await asyncio.wait_for(call(RemoteHostConfig("host"), "probe", {}, timeout_s=5), 15)
    assert error.value.code == "response_too_large"


@pytest.mark.skipif(os.name == "nt", reason="Windows cannot create a directory ending in a space")
@pytest.mark.asyncio
async def test_probe_preserves_git_root_whitespace(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    repo = tmp_path / " repo "
    repo.mkdir()
    await asyncio.to_thread(subprocess.run, ["git", "init", str(repo)], check=True, capture_output=True)
    result = await call(RemoteHostConfig("host"), "probe", {"path": str(repo)}, timeout_s=10)
    assert result["git_root"] == str(repo)
