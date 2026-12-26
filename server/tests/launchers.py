"""Install fake CLI launchers that work on POSIX and Windows.

On Windows the launcher is an npm-style ``<name>.cmd`` plus ``<name>.ps1`` pair, so
tests run through the product's ``prepare_command`` path.
"""

from __future__ import annotations

import filecmp
import os
import shlex
import shutil
import sys
from collections.abc import Sequence
from pathlib import Path


def _ps_literal(token: str) -> str:
    return "'" + token.replace("'", "''") + "'"


def install_launcher(bin_dir: Path, name: str, script: Path, args: Sequence[str] = ()) -> Path:
    """Write a launcher that runs ``sys.executable script *args`` plus caller arguments.

    The launcher sets ``FAKE_CLI_NAME`` so a fake can answer as the backend it stands for.

    Returns the path ``shutil.which(name, path=str(bin_dir))`` resolves to.
    """
    if sys.platform != "win32":
        launcher = bin_dir / name
        fixed = " ".join(shlex.quote(token) for token in (sys.executable, str(script), *args))
        launcher.write_text(f'#!/bin/sh\nFAKE_CLI_NAME={shlex.quote(name)} exec {fixed} "$@"\n', encoding="utf-8")
        launcher.chmod(0o755)
        return launcher

    if not (shutil.which("pwsh") or shutil.which("powershell")):
        raise RuntimeError("PowerShell is required to install a Windows test launcher")
    fixed = " ".join(_ps_literal(token) for token in (sys.executable, str(script), *args))
    (bin_dir / f"{name}.ps1").write_text(
        f"$env:FAKE_CLI_NAME = {_ps_literal(name)}\n& {fixed} @args\nexit $LASTEXITCODE\n",
        encoding="utf-8",
    )
    batch = " ".join(f'"{token}"' for token in (sys.executable, str(script), *args))
    launcher = bin_dir / f"{name}.cmd"
    launcher.write_text(f'@set "FAKE_CLI_NAME={name}"\r\n@{batch} %*\r\n', encoding="utf-8")
    return launcher


def install_refract_launcher(bin_dir: Path, binary: str) -> None:
    """Put the binary that REFRACT_BIN names first on the daemon PATH, under the name `refract`."""
    link = bin_dir / ("refract.exe" if sys.platform == "win32" else "refract")
    if link.exists() and filecmp.cmp(binary, link):
        # Windows can hold the program of a killed process for a moment, so a restart keeps the file.
        return
    link.unlink(missing_ok=True)
    try:
        os.link(binary, link)
    except OSError:  # The binary is on another volume.
        shutil.copy2(binary, link)
