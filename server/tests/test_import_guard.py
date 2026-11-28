"""Core imports must not load the optional TUI dependencies."""

from __future__ import annotations

import subprocess
import sys

CHECK = """
import sys
import refract.cli
import refract.config.write
import refract.runtime
loaded = sorted(name for name in ("textual", "tomlkit") if name in sys.modules)
print(",".join(loaded))
"""


def test_core_imports_do_not_load_textual_or_tomlkit() -> None:
    result = subprocess.run(
        [sys.executable, "-c", CHECK], capture_output=True, text=True, check=True, timeout=60
    )

    assert result.stdout.strip() == ""
