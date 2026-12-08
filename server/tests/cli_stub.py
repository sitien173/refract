"""Install fake backend CLI executables that the library launches."""

from __future__ import annotations

import json
import shutil
from collections.abc import Iterable
from pathlib import Path

import pytest

from tests.launchers import install_launcher

FAKE_CLI = Path(__file__).parent / "fixtures" / "fake_cli" / "fake_cli.py"


def stub_cli(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    executable: str,
    lines: Iterable[str] = (),
    *,
    exit_code: int = 0,
    sleep_s: float = 0.0,
    record: Path | None = None,
    pid_file: Path | None = None,
    raw_hex: Iterable[str] = (),
    log_text: str | None = None,
    last_message: str | None = None,
    stderr_lines: Iterable[str] = (),
    models_lines: Iterable[str] | None = None,
    models_stderr_lines: Iterable[str] = (),
    models_exit_code: int | None = None,
    models_sleep_s: float = 0.0,
    models_crlf: bool = False,
    models_count_file: Path | None = None,
) -> None:
    """Make ``executable`` resolve to a launcher that runs ``FAKE_CLI``.

    ``lines`` are printed after ``raw_hex`` entries, which are written as raw bytes.
    ``last_message`` is written to the ``-o`` path when the backend passes one.
    ``shutil.which`` still resolves every other executable name normally.
    """
    bin_dir = tmp_path / f"fake-{executable}-bin"
    bin_dir.mkdir(exist_ok=True)
    config = tmp_path / f"fake-{executable}.json"
    payload: dict[str, object] = {
        "name": executable,
        "lines": list(lines),
        "raw_hex": list(raw_hex),
        "exit_code": exit_code,
        "sleep_s": sleep_s,
        "record": None if record is None else str(record),
        "pid_file": None if pid_file is None else str(pid_file),
        "log_text": log_text,
        "last_message": last_message,
    }
    if stderr_lines:
        payload["stderr_lines"] = list(stderr_lines)
    if models_lines is not None:
        payload["models_lines"] = list(models_lines)
    if models_stderr_lines:
        payload["models_stderr_lines"] = list(models_stderr_lines)
    if models_exit_code is not None:
        payload["models_exit_code"] = models_exit_code
    if models_sleep_s:
        payload["models_sleep_s"] = models_sleep_s
    if models_crlf:
        payload["models_crlf"] = True
    if models_count_file is not None:
        payload["models_count_file"] = str(models_count_file)
    config.write_text(json.dumps(payload), encoding="utf-8")
    launcher = install_launcher(bin_dir, executable, FAKE_CLI, [str(config)])

    previous = shutil.which
    fake_path = str(launcher)
    monkeypatch.setattr(
        shutil,
        "which",
        lambda name, *args, **kwargs: fake_path if name == executable else previous(name, *args, **kwargs),
    )


__all__ = ["FAKE_CLI", "stub_cli"]
