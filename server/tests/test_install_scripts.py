"""The install scripts against a local release: scripts/install.sh, or scripts/install.ps1 on Windows."""

from __future__ import annotations

import functools
import hashlib
import http.server
import os
import re
import subprocess
import tarfile
import threading
import zipfile
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

REPOSITORY = Path(__file__).resolve().parents[2]
_WINDOWS = os.name == "nt"
_BINARY_NAME = "refract.exe" if _WINDOWS else "refract"
_SCRIPT = REPOSITORY / "scripts" / ("install.ps1" if _WINDOWS else "install.sh")
_POWERSHELL = ("powershell", "-NoProfile", "-ExecutionPolicy", "Bypass")


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        return None


class FakeRelease:
    """A local HTTP server with one release asset. A program that prints its version stands for the binary."""

    def __init__(self, folder: Path, url: str) -> None:
        self.url = url
        if os.name == "nt":
            program = Path(os.environ["SYSTEMROOT"]) / "System32" / "curl.exe"
            reply = subprocess.run([program, "--version"], capture_output=True, text=True, check=True).stdout
            found = re.search(r"\d+\.\d+\.\d+", reply)
            assert found, reply
            self.version = found[0]
            self.asset = folder / f"refract-{self.version}-x86_64-pc-windows-msvc.zip"
            with zipfile.ZipFile(self.asset, "w") as archive:
                archive.write(program, "refract.exe")
        else:
            self.version = "9.8.7"
            system, machine = os.uname().sysname, os.uname().machine
            arch = "aarch64" if machine in ("arm64", "aarch64") else "x86_64"
            vendor = "apple-darwin" if system == "Darwin" else "unknown-linux-gnu"
            self.asset = folder / f"refract-{self.version}-{arch}-{vendor}.tar.gz"
            program = folder / "refract"
            program.write_text("#!/bin/sh\necho refract 9.8.7\n", encoding="utf-8")
            program.chmod(0o755)
            with tarfile.open(self.asset, "w:gz") as archive:
                archive.add(program, "refract")
        digest = hashlib.sha256(self.asset.read_bytes()).hexdigest()
        self.checksum = self.asset.with_name(self.asset.name + ".sha256")
        self.checksum.write_text(f"{digest}  {self.asset.name}\n", encoding="utf-8")


@pytest.fixture
def fake_release(tmp_path: Path) -> Iterator[FakeRelease]:
    folder = tmp_path / "release"
    folder.mkdir()
    server = http.server.ThreadingHTTPServer(
        ("127.0.0.1", 0), functools.partial(_QuietHandler, directory=str(folder))
    )
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield FakeRelease(folder, f"http://127.0.0.1:{server.server_address[1]}")
    finally:
        server.shutdown()
        server.server_close()


def _install(release: FakeRelease, directory: Path, **extra: str) -> subprocess.CompletedProcess[str]:
    argv = [*_POWERSHELL, "-File", str(_SCRIPT)] if _WINDOWS else ["sh", str(_SCRIPT)]
    # PowerShell 7 puts its own modules in PSModulePath, and Windows PowerShell cannot load them.
    env = {name: value for name, value in os.environ.items() if name.upper() != "PSMODULEPATH"}
    env.update(
        REFRACT_VERSION=release.version,
        REFRACT_DOWNLOAD_URL=release.url,
        REFRACT_INSTALL_DIR=str(directory),
        **{"REFRACT_NO_MODIFY_PATH": "1", "HOME": str(directory.parent), "SHELL": "/bin/sh", **extra},
    )
    return subprocess.run(argv, env=env, capture_output=True, text=True, errors="replace", timeout=120, check=False)


def test_install_script_installs_the_release_binary(fake_release: FakeRelease, tmp_path: Path) -> None:
    directory = tmp_path / "home" / "bin"
    reply = _install(fake_release, directory)
    assert reply.returncode == 0, reply.stdout + reply.stderr
    binary = directory / _BINARY_NAME
    version = subprocess.run([str(binary), "--version"], capture_output=True, text=True, check=True).stdout
    assert fake_release.version in version
    assert f"Add {directory} to your PATH." in reply.stdout
    assert [path.name for path in directory.iterdir()] == [binary.name]


@pytest.mark.parametrize("broken", ["checksum", "missing"])
def test_install_script_keeps_the_old_binary_on_a_bad_download(
    fake_release: FakeRelease, tmp_path: Path, broken: str
) -> None:
    directory = tmp_path / "home" / "bin"
    directory.mkdir(parents=True)
    binary = directory / _BINARY_NAME
    binary.write_bytes(b"old")
    if broken == "checksum":
        fake_release.checksum.write_text(f"{'0' * 64}  {fake_release.asset.name}\n", encoding="utf-8")
    else:
        fake_release.asset.unlink()
    reply = _install(fake_release, directory)
    assert reply.returncode != 0
    assert ("SHA-256" if broken == "checksum" else "cannot download") in reply.stdout + reply.stderr
    assert binary.read_bytes() == b"old"


@pytest.mark.skipif(os.name == "nt", reason="the Windows script writes the registry of the user")
def test_install_script_adds_the_directory_to_the_profile_once(fake_release: FakeRelease, tmp_path: Path) -> None:
    directory = tmp_path / "home" / "bin"
    for _ in range(2):
        assert _install(fake_release, directory, REFRACT_NO_MODIFY_PATH="0").returncode == 0
    profile = (tmp_path / "home" / ".profile").read_text(encoding="utf-8")
    assert profile.count(f'export PATH="{directory}:$PATH"') == 1
