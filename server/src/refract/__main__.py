"""Run the refract CLI with `python -m refract`, as the per-user service does."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path


def _attach_missing_streams() -> None:
    """pythonw.exe has no console streams. Send them to the service log so writes do not fail."""
    if sys.stdout is not None and sys.stderr is not None:
        return
    from refract.config import refract_home
    from refract.service import SERVICE_LOG

    home = refract_home()
    home.mkdir(parents=True, exist_ok=True)
    stream = (home / SERVICE_LOG).open("a", encoding="utf-8", buffering=1)
    sys.stdout = sys.stdout or stream
    sys.stderr = sys.stderr or stream


def _serve_with_hidden_console() -> bool:
    """Start `python.exe -m refract serve` with a hidden console when the Windows service runs pythonw.exe.

    pythonw.exe has no console, so Windows opens a visible window for each console program that the daemon starts,
    such as a worker CLI or `agy usage`. Under python.exe with a hidden console, those programs share that console
    and open no window. Return True when the new daemon process started, so this process can exit.
    """
    if sys.platform != "win32" or sys.argv[1:2] != ["serve"] or Path(sys.executable).name.lower() != "pythonw.exe":
        return False
    console_python = Path(sys.executable).with_name("python.exe")
    if not console_python.is_file():
        return False
    from refract.config import refract_home
    from refract.runner.processes import detached_kwargs
    from refract.service import SERVICE_LOG

    home = refract_home()
    home.mkdir(parents=True, exist_ok=True)
    with (home / SERVICE_LOG).open("a", encoding="utf-8") as log_file:
        subprocess.Popen(
            [str(console_python), "-m", "refract", *sys.argv[1:]],
            stdin=subprocess.DEVNULL,
            stdout=log_file,
            stderr=subprocess.STDOUT,
            **detached_kwargs(),
        )
    return True


if __name__ == "__main__":
    if _serve_with_hidden_console():
        sys.exit(0)
    _attach_missing_streams()
    from refract.cli import main

    main()
