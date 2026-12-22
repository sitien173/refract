"""`python -m refract`: the Windows service relaunch under a hidden console."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

import refract.__main__ as entry
from refract.runner import processes


@pytest.fixture
def windows_pythonw(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> tuple[list[tuple[tuple[Any, ...], dict[str, Any]]], Path]:
    scripts = tmp_path / "Scripts"
    scripts.mkdir()
    (scripts / "pythonw.exe").write_bytes(b"")
    (scripts / "python.exe").write_bytes(b"")
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(entry.sys, "platform", "win32")
    monkeypatch.setattr(entry.sys, "executable", str(scripts / "pythonw.exe"))
    monkeypatch.setattr(entry.sys, "argv", ["C:\\refract\\__main__.py", "serve"])
    # Patch the flags, not os.name: os.name "nt" makes pathlib build WindowsPath on Linux and macOS.
    monkeypatch.setattr(processes, "detached_kwargs", lambda: {"creationflags": 0x200 | processes.CREATE_NO_WINDOW})
    seen: list[tuple[tuple[Any, ...], dict[str, Any]]] = []
    monkeypatch.setattr(entry.subprocess, "Popen", lambda *args, **kwargs: seen.append((args, kwargs)))
    return seen, home


def test_pythonw_serve_starts_python_exe_with_a_hidden_console_and_logs_to_the_service_log(windows_pythonw) -> None:
    seen, home = windows_pythonw
    assert entry._serve_with_hidden_console() is True
    (args, kwargs), = seen
    assert args == ([str(Path(entry.sys.executable).with_name("python.exe")), "-m", "refract", "serve"],)
    assert kwargs["creationflags"] == 0x200 | processes.CREATE_NO_WINDOW
    assert kwargs["stdin"] is entry.subprocess.DEVNULL
    assert kwargs["stderr"] is entry.subprocess.STDOUT
    assert Path(kwargs["stdout"].name) == home / "service.log"


@pytest.mark.parametrize("case", ["python_exe", "other_command", "posix", "no_python_exe"])
def test_other_runs_do_not_relaunch(windows_pythonw, monkeypatch: pytest.MonkeyPatch, case: str) -> None:
    seen, _home = windows_pythonw
    if case == "python_exe":
        monkeypatch.setattr(entry.sys, "executable", str(Path(entry.sys.executable).with_name("python.exe")))
    elif case == "other_command":
        monkeypatch.setattr(entry.sys, "argv", ["C:\\refract\\__main__.py", "status"])
    elif case == "posix":
        monkeypatch.setattr(entry.sys, "platform", "linux")
    else:
        Path(entry.sys.executable).with_name("python.exe").unlink()
    assert entry._serve_with_hidden_console() is False
    assert seen == []
