"""Workspace setup config: runtime values and the file schema for ``[[workspace_setup]]``.

``models.py`` imports this module, so this module cannot import ``models.py``. The small
``_Model`` base, ``PositiveInt`` alias, and ``_stripped`` helper below repeat the file-schema
rules of ``models.py`` for that reason.
"""

from __future__ import annotations

import warnings
from dataclasses import dataclass
from pathlib import PurePosixPath, PureWindowsPath
from typing import Annotated

from pydantic import BaseModel, ConfigDict, Field, field_validator
from pydantic_core import PydanticCustomError

DEFAULT_WORKSPACE_SETUP_TIMEOUT_S = 900

PositiveInt = Annotated[int, Field(ge=1)]


@dataclass(slots=True, frozen=True)
class SetupCommand:
    """One workspace setup command run as an argv list inside a project-relative directory."""

    cwd: str
    argv: tuple[str, ...]


@dataclass(slots=True, frozen=True)
class WorkspaceSetup:
    """Per-project workspace preparation steps configured in the global config."""

    root: str
    copy: tuple[str, ...] = ()
    commands: tuple[SetupCommand, ...] = ()
    timeout_s: int = DEFAULT_WORKSPACE_SETUP_TIMEOUT_S


# File schema. Every model forbids unknown keys and uses strict types.


class _Model(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


def _stripped(value: str) -> str:
    text = value.strip()
    if not text:
        raise PydanticCustomError("empty_string", "must not be empty")
    return text


# Windows resolves these names to a device, whatever the directory or extension. The
# port numbers start at 1, because Windows does not reserve COM0 or LPT0. The
# superscript digits are the forms that Windows also treats as COM and LPT ports.
_WINDOWS_DEVICE_NAMES = frozenset(
    {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"}
    | {f"{port}{digit}" for port in ("COM", "LPT") for digit in "123456789\u00b9\u00b2\u00b3"}
)


def _is_unsafe_segment(segment: str) -> bool:
    """Return True when Windows resolves the segment to a device or a different path.

    The checks run on every OS, because the same config file can reach a Windows daemon.
    """
    if segment == ".":
        return False
    if ":" in segment or segment.endswith((".", " ")):
        return True
    # Windows reads the device name before the first dot and ignores spaces after it.
    return segment.split(".", 1)[0].rstrip(" ").upper() in _WINDOWS_DEVICE_NAMES


def _check_project_relative_path(value: str) -> str:
    stripped = value.strip()
    if not stripped or "\x00" in value:
        raise PydanticCustomError("invalid_workspace_path", "must be a valid project-relative path")
    normalized = stripped.replace("\\", "/")
    posix = PurePosixPath(normalized)
    win = PureWindowsPath(stripped)
    if (
        posix.is_absolute()
        or win.is_absolute()
        or bool(win.drive)
        or bool(win.root)
        or ".." in posix.parts
        or ".." in win.parts
    ):
        raise PydanticCustomError("invalid_workspace_path", "must be a valid project-relative path")
    # Check the raw value, so a trailing space that strip() removes still fails.
    if any(
        _is_unsafe_segment(segment)
        for segment in value.replace("\\", "/").split("/")
        if segment
    ):
        raise PydanticCustomError("invalid_workspace_path", "must be a valid project-relative path")
    return value


class SetupCommandFile(_Model):
    cwd: str
    argv: Annotated[list[str], Field(min_length=1)]

    @field_validator("cwd")
    @classmethod
    def _cwd(cls, value: str) -> str:
        return _check_project_relative_path(value)

    @field_validator("argv")
    @classmethod
    def _argv(cls, value: list[str]) -> list[str]:
        if not value or not value[0].strip() or any("\x00" in item for item in value):
            raise PydanticCustomError(
                "invalid_setup_argv",
                "argv must start with a command and contain no NUL bytes",
            )
        return value


# Silence Pydantic v2's warning that field "copy" shadows deprecated BaseModel.copy.
with warnings.catch_warnings():
    warnings.filterwarnings(
        "ignore",
        message='Field name "copy" in "WorkspaceSetupFile" shadows an attribute in parent "_Model"',
        category=UserWarning,
    )

    class WorkspaceSetupFile(_Model):
        root: str
        copy: list[str] = []
        commands: list[SetupCommandFile] = []
        timeout_s: PositiveInt = DEFAULT_WORKSPACE_SETUP_TIMEOUT_S

        @field_validator("root")
        @classmethod
        def _root(cls, value: str) -> str:
            text = _stripped(value)
            if "\x00" in text:
                raise PydanticCustomError("invalid_workspace_path", "must not contain NUL")
            return text

        @field_validator("copy")
        @classmethod
        def _copy(cls, value: list[str]) -> list[str]:
            return [_check_project_relative_path(item) for item in value]
