"""Isolated home directories shared by updater tests."""

from __future__ import annotations

from pathlib import Path


class Env:
    def __init__(self, root: Path) -> None:
        self.root = root
        self.home = root / "home"
        self.refract_home = root / "refract-home"
        self.home.mkdir()
