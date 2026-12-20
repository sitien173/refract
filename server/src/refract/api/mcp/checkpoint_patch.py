"""Write a checkpoint diff patch to an owner-only file."""

from __future__ import annotations

import os
import uuid
from pathlib import Path


def write_patch(directory: Path, patch: str) -> Path:
    """Write the patch to a new owner-only file in directory."""
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    target = directory / f"{uuid.uuid4()}.patch"
    descriptor = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0), 0o600)
    with os.fdopen(descriptor, "wb") as handle:
        handle.write(patch.encode("utf-8"))
    return target
