"""Run the refract CLI with `python -m refract`, as the per-user service does."""

from __future__ import annotations

import sys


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


if __name__ == "__main__":
    _attach_missing_streams()
    from refract.cli import main

    main()
