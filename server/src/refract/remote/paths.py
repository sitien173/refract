"""Parse remote project addresses without changing local paths."""

from __future__ import annotations

import re
from dataclasses import dataclass


@dataclass(frozen=True)
class RemotePath:
    host: str
    path: str


def parse_remote_path(value: str) -> RemotePath | None:
    if not value.startswith("ssh://"):
        return None
    host, separator, path = value[6:].partition("/")
    if not separator or not host or host.startswith("-"):
        raise ValueError("Invalid remote project path")
    path = "/" + path
    if re.match(r"^/[A-Za-z]:/", path):
        path = path[1:]
    return RemotePath(host, path)


def format_remote_path(host: str, path: str) -> str:
    if not path.startswith("/") and not re.match(r"^[A-Za-z]:[/\\]", path):
        raise ValueError("Remote path must be absolute")
    return f"ssh://{host}/" + path.lstrip("/").replace("\\", "/")
