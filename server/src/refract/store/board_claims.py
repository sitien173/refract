"""Claimed paths of a plan board: the overlap error, path normalization, and comparison keys."""

from __future__ import annotations

import posixpath
import re

from refract.models import OrchestrationError


class ClaimConflict(OrchestrationError):
    """A claimed path overlaps a path that another phase already claims."""

    def __init__(self, path: str, phase: int, other_path: str) -> None:
        super().__init__(
            f"Claim {path!r} overlaps {other_path!r}, which phase {phase} claims.",
            code="invalid_request",
            next_action="Run the overlapping phases one after the other, or claim disjoint paths.",
        )
        self.path = path
        self.phase = phase
        self.other_path = other_path


def _invalid(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_request", next_action=next_action)


def normalize_claim(path: str) -> str:
    """Return the POSIX relative form of a claimed path, or raise invalid_request."""
    if not isinstance(path, str) or not path.strip() or "\x00" in path:
        raise _invalid("A claimed path must be a non-empty string.", "Pass project-relative file or directory paths.")
    raw = path.strip().replace("\\", "/")
    if raw.startswith("/") or re.match(r"[A-Za-z]:", raw):
        raise _invalid(f"Claimed path {path!r} is absolute.", "Pass project-relative file or directory paths.")
    normalized = posixpath.normpath(raw)
    if normalized in ("", ".") or normalized == ".." or normalized.startswith("../"):
        raise _invalid(f"Claimed path {path!r} leaves the project.", "Pass project-relative file or directory paths.")
    return normalized


def claim_key(path: str, *, casefold: bool) -> str:
    return path.casefold() if casefold else path


def keys_overlap(left: str, right: str) -> bool:
    return left == right or left.startswith(right + "/") or right.startswith(left + "/")
