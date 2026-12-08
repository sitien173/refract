"""Valid reasoning levels per backend."""

from __future__ import annotations

from collections.abc import Mapping
from types import MappingProxyType

BACKEND_REASONING_VALUES: Mapping[str, tuple[str, ...]] = MappingProxyType(
    {
        "claude": ("low", "medium", "high", "xhigh", "max"),
        "codex": (
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ),
        "pi": ("off", "minimal", "low", "medium", "high", "xhigh", "max"),
        "agy": ("low", "medium", "high", "xhigh"),
    }
)

ALL_REASONING_VALUES: frozenset[str] = frozenset().union(*BACKEND_REASONING_VALUES.values())

__all__ = [
    "ALL_REASONING_VALUES",
    "BACKEND_REASONING_VALUES",
]
