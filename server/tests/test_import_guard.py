"""Startup imports must not load tomlkit."""

from __future__ import annotations

import subprocess
import sys

CHECK = """
import sys
import refract.cli
import refract.config.write
import refract.runtime
print("tomlkit" in sys.modules)
"""


def test_core_imports_do_not_load_tomlkit() -> None:
    result = subprocess.run(
        [sys.executable, "-c", CHECK], capture_output=True, text=True, check=True, timeout=60
    )

    assert result.stdout.strip() == "False"
