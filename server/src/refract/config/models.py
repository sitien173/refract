"""Config models: runtime dataclasses and the pydantic file schema."""

from __future__ import annotations

import ipaddress
import re
from dataclasses import dataclass, field
from pathlib import Path
from typing import Annotated, Any, Literal
from urllib.parse import urlsplit

from pydantic import (
    BaseModel,
    BeforeValidator,
    ConfigDict,
    Field,
    PrivateAttr,
    ValidationError,
    ValidationInfo,
    field_validator,
    model_validator,
)
from pydantic_core import PydanticCustomError

from refract.config.inspection import ConfigIssue
from refract.config.reasoning import ALL_REASONING_VALUES
from refract.logging_setup import is_log_file_disabled

DEFAULT_PORT = 8765
DEFAULT_TELEGRAM_HOST = "127.0.0.1"
DEFAULT_TELEGRAM_PORT = 8766
DEFAULT_ASK_TIMEOUT_S = 300
DEFAULT_QUOTA_THRESHOLD_PERCENT = 95
REFRACT_DIR = ".refract"
CONFIG_FILE = "config.toml"
SCHEMA_VERSION = 4

RetryCode = Literal[
    "timeout", "service_error", "execution_error", "stdin_failed", "no_output",
    "context_overflow", "bad_cwd", "invalid_prompt", "invalid_args",
    "unsupported_option", "invalid_model", "missing_cli", "spawn_failed", "auth",
]
Backend = Literal["agy", "codex", "pi", "claude"]
LogLevel = Literal["CRITICAL", "ERROR", "WARNING", "INFO", "DEBUG"]
Strategy = Literal["quota-first", "round-robin"]
DEFAULT_STRATEGY: Strategy = "quota-first"
ROUTE_STRATEGIES = frozenset({"quota-first", "round-robin"})


# Runtime values built from a validated file. Other modules import these names.


@dataclass(slots=True, frozen=True)
class RetryPolicy:
    attempts: int = 0
    codes: tuple[str, ...] = ()
    patterns: tuple[str, ...] = ()


@dataclass(slots=True, frozen=True)
class TargetConfig:
    id: str
    backend: str
    model: str = ""
    backend_profile: str = ""
    reasoning: str = ""
    system_prompt: str = ""
    args: tuple[str, ...] = ()
    max_concurrency: int = 1
    retry: RetryPolicy = RetryPolicy()
    env: dict[str, str] = field(default_factory=dict, repr=False)


@dataclass(slots=True, frozen=True)
class TargetSelection:
    """Targets, timeout, reasoning override, and route strategy for one agent inside a profile."""

    targets: tuple[str, ...]
    timeout_s: int = 0
    reasoning: str = ""
    strategy: str = DEFAULT_STRATEGY


@dataclass(slots=True, frozen=True)
class ProfileDeclaration:
    """Normalized raw declaration for one profile."""

    extends: str | None = None
    agents: dict[str, TargetSelection] = field(default_factory=dict)


@dataclass(slots=True, frozen=True)
class LoggingConfig:
    """Application log sinks and retention policy."""

    level: str = "INFO"
    file: Path | None = None
    max_bytes: int = 10 * 1024 * 1024
    backup_count: int = 5


@dataclass(slots=True, frozen=True)
class NotificationsConfig:
    """Desktop notification settings."""

    enabled: bool = False


@dataclass(slots=True, frozen=True)
class TelegramConfig:
    """Telegram mini app gateway settings."""

    user_id: int
    public_url: str
    port: int = DEFAULT_TELEGRAM_PORT
    host: str = DEFAULT_TELEGRAM_HOST


@dataclass(slots=True, frozen=True)
class DaemonConfig:
    home: Path
    host: str = "127.0.0.1"
    port: int = DEFAULT_PORT
    max_jobs: int = 4
    default_profile: str = ""
    targets: tuple[TargetConfig, ...] = field(default_factory=tuple)
    profiles: dict[str, dict[str, TargetSelection]] = field(default_factory=dict)
    profile_declarations: dict[str, ProfileDeclaration] = field(default_factory=dict)
    # Keyed by (profile, agent) for an entry issue and (profile, None) for a profile issue.
    profile_issues: dict[tuple[str, str | None], ConfigIssue] = field(default_factory=dict)
    config_path: Path | None = None
    config_revision: str = ""
    config_modification_time: str = ""
    config_loaded_at: str = ""
    logging: LoggingConfig = field(default_factory=LoggingConfig)
    notifications: NotificationsConfig = field(default_factory=NotificationsConfig)
    telegram: TelegramConfig | None = None
    breaker_failure_threshold: int = 3
    breaker_base_cooldown_s: int = 60
    breaker_max_cooldown_s: int = 900
    ask_timeout_s: int = DEFAULT_ASK_TIMEOUT_S
    mcp_auth: bool = False
    quota_threshold_percent: int = DEFAULT_QUOTA_THRESHOLD_PERCENT

    @property
    def database_path(self) -> Path:
        return self.home / "refract.db"

    @property
    def revision(self) -> str:
        """The global source revision used by this catalog."""
        return self.config_revision


# File schema. Every model forbids unknown keys and uses strict types.

PositiveInt = Annotated[int, Field(ge=1)]


class _Model(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


def _stripped(value: str) -> str:
    text = value.strip()
    if not text:
        raise PydanticCustomError("empty_string", "must not be empty")
    return text


def args_violation(
    backend: str, args: list[str] | tuple[str, ...],
) -> Literal["args_nul", "args_reserved_token", "args_workspace_override"] | None:
    """Return the error code for argv that overrides transport or workspace limits."""
    if any("\x00" in item for item in args):
        return "args_nul"
    if "--" in args:
        return "args_reserved_token"
    if backend == "codex" and any(
        item in {"--cd", "-C"}
        or item.startswith("--cd=")
        or (item.startswith("-C") and len(item) > 2)
        for item in args
    ):
        return "args_workspace_override"
    return None


class RetryFile(_Model):
    attempts: Annotated[int, Field(ge=0)] = 0
    codes: list[RetryCode] = []
    patterns: list[Annotated[str, Field(min_length=1)]] = []


class SelectionFile(_Model):
    targets: Annotated[list[str], Field(min_length=1)]
    timeout_s: Annotated[int, Field(ge=0)] = 0
    reasoning: str = ""
    strategy: str = DEFAULT_STRATEGY

    @model_validator(mode="before")
    @classmethod
    def _shorthand(cls, value: Any) -> Any:
        """Accept ``"id"`` and ``["id", ...]`` as shorthand for ``{targets = ...}``."""
        if isinstance(value, str):
            return {"targets": [value]}
        if isinstance(value, list):
            return {"targets": value}
        if isinstance(value, dict) and isinstance(value.get("targets"), str):
            return {**value, "targets": [value["targets"]]}
        return value

    @field_validator("targets")
    @classmethod
    def _strip_targets(cls, value: list[str]) -> list[str]:
        return [item.strip() for item in value]

    @field_validator("reasoning")
    @classmethod
    def _reasoning(cls, value: str) -> str:
        if value and value not in ALL_REASONING_VALUES:
            raise PydanticCustomError("invalid_reasoning", "invalid reasoning level")
        return value

    @field_validator("strategy")
    @classmethod
    def _strategy(cls, value: str) -> str:
        if value not in ROUTE_STRATEGIES:
            raise PydanticCustomError("invalid_strategy", "invalid route strategy")
        return value


NAME_PATTERN = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
_LEGACY_AGENT_KEYS = frozenset({"implement", "review", "consult", "other"})


def is_valid_agent_name(name: str) -> bool:
    """True when ``name`` matches the agent name pattern and is not a legacy v3 name."""
    return name not in _LEGACY_AGENT_KEYS and NAME_PATTERN.fullmatch(name) is not None


class ProfileFile(_Model):
    model_config = ConfigDict(extra="allow", strict=True, frozen=True)

    extends: str | None = None
    _selections: dict[str, SelectionFile] = PrivateAttr(default_factory=dict)
    _entry_errors: dict[str, tuple[str, tuple[str | int, ...]]] = PrivateAttr(default_factory=dict)

    @field_validator("extends")
    @classmethod
    def _extends(cls, value: str | None) -> str | None:
        return None if value is None else _stripped(value)

    @model_validator(mode="after")
    def _split_agents(self) -> ProfileFile:
        """Keep each valid entry and record the first error of each bad one."""
        selections: dict[str, SelectionFile] = {}
        errors: dict[str, tuple[str, tuple[str | int, ...]]] = {}
        for key, value in (self.model_extra or {}).items():
            if not is_valid_agent_name(key):
                errors[key] = ("invalid_agent_name", (key,))
                continue
            try:
                selections[key] = SelectionFile.model_validate(value)
            except ValidationError as exc:
                item = exc.errors(include_url=False, include_context=False, include_input=False)[0]
                errors[key] = (item["type"], (key, *item["loc"]))
        object.__setattr__(self, "_selections", selections)
        object.__setattr__(self, "_entry_errors", errors)
        return self

    def agents(self) -> dict[str, SelectionFile]:
        return dict(self._selections)

    def entry_errors(self) -> dict[str, tuple[str, tuple[str | int, ...]]]:
        """Per agent key, the error code and the loc below the profile."""
        return dict(self._entry_errors)

    def is_empty(self) -> bool:
        return self.extends is None and not self.model_extra


def _check_env(value: Any) -> Any:
    if not isinstance(value, dict):
        return value
    for key, item in value.items():
        if not isinstance(key, str) or not key:
            raise PydanticCustomError("env_key_empty", "key must not be empty")
        if "=" in key:
            raise PydanticCustomError("env_key_equals", "key must not contain '='")
        if "\x00" in key:
            raise PydanticCustomError("env_key_nul", "key must not contain NUL")
        if key.startswith("REFRACT_ASK_") or key == "REFRACT_TOKEN":
            raise PydanticCustomError("env_key_reserved", "key uses a protected name or prefix")
        if isinstance(item, str):
            if "\x00" in item:
                raise PydanticCustomError("env_value_nul", "value must not contain NUL")
            if "${" in item:
                raise PydanticCustomError("env_value_interpolation", "value must be literal")
    return value


class TargetFile(_Model):
    id: str
    backend: Backend
    model: str = ""
    backend_profile: str = ""
    reasoning: str = ""
    system_prompt: str = ""
    args: list[str] = []
    max_concurrency: PositiveInt = 1
    retry: RetryFile = RetryFile()
    env: dict[str, str] = {}

    @field_validator("id")
    @classmethod
    def _id(cls, value: str) -> str:
        return _stripped(value)

    @field_validator("args")
    @classmethod
    def _args(cls, value: list[str], info: ValidationInfo) -> list[str]:
        code = args_violation(info.data.get("backend", ""), value)
        if code is not None:
            raise PydanticCustomError(code, "invalid target args")
        return value

    @field_validator("env", mode="before")
    @classmethod
    def _env(cls, value: Any) -> Any:
        return _check_env(value)


class DaemonFile(_Model):
    host: str = "127.0.0.1"
    port: Annotated[int, Field(ge=1, le=65535)] = DEFAULT_PORT
    max_jobs: PositiveInt = 4
    default_profile: str
    breaker_failure_threshold: PositiveInt = 3
    breaker_base_cooldown_s: PositiveInt = 60
    breaker_max_cooldown_s: PositiveInt = 900
    ask_timeout_s: PositiveInt = DEFAULT_ASK_TIMEOUT_S
    mcp_auth: bool = False
    quota_threshold_percent: Annotated[int, Field(ge=1, le=100)] = DEFAULT_QUOTA_THRESHOLD_PERCENT

    @field_validator("host", "default_profile")
    @classmethod
    def _text(cls, value: str) -> str:
        return _stripped(value)

    @field_validator("breaker_max_cooldown_s")
    @classmethod
    def _ordered(cls, value: int, info: ValidationInfo) -> int:
        if value < info.data.get("breaker_base_cooldown_s", 0):
            raise PydanticCustomError("breaker_order", "must be >= breaker_base_cooldown_s")
        return value


class LoggingFile(_Model):
    level: str = "INFO"
    file: Any = "refract.log"
    max_bytes: PositiveInt = 10 * 1024 * 1024
    backup_count: Annotated[int, Field(ge=0)] = 5

    @field_validator("level")
    @classmethod
    def _level(cls, value: str) -> str:
        level = value.strip().upper()
        if level not in LogLevel.__args__:
            raise PydanticCustomError("log_level", "must be a known log level")
        return level

    @field_validator("file")
    @classmethod
    def _file(cls, value: Any) -> str | None:
        """A path string, or ``None`` when the value is a disable sentinel."""
        if value is False:
            return None
        if not isinstance(value, str):
            raise PydanticCustomError("log_file_type", "must be a path string or false")
        return None if is_log_file_disabled(value) else value


class NotificationsFile(_Model):
    enabled: bool = False


class TelegramFile(_Model):
    user_id: PositiveInt
    public_url: str
    port: Annotated[int, Field(ge=1, le=65535)] = DEFAULT_TELEGRAM_PORT
    host: str = DEFAULT_TELEGRAM_HOST

    @field_validator("public_url")
    @classmethod
    def _public_url(cls, value: str) -> str:
        url = value.strip()
        if not url.startswith("https://") or any(ch.isspace() for ch in url):
            raise PydanticCustomError("telegram_public_url", "must start with https://")
        parsed = urlsplit(url)
        try:
            _ = parsed.port
        except ValueError as exc:
            raise PydanticCustomError("telegram_public_url", "must start with https://") from exc
        if (
            not parsed.hostname
            or parsed.username is not None
            or parsed.password is not None
            or "?" in url
            or "#" in url
        ):
            raise PydanticCustomError("telegram_public_url", "must start with https://")
        return url.rstrip("/")

    @field_validator("host")
    @classmethod
    def _host(cls, value: str) -> str:
        try:
            return str(ipaddress.ip_address(value))
        except ValueError as exc:
            raise PydanticCustomError("telegram_host", "must be an IPv4 or IPv6 address") from exc


def _check_schema_version(value: Any) -> Any:
    """Reject booleans and floats, which ``Literal[4]`` would accept as ``4``."""
    if isinstance(value, bool) or not isinstance(value, int):
        raise PydanticCustomError("literal_error", "must be the integer 4")
    return value


class ConfigFile(_Model):
    schema_version: Annotated[Literal[4], BeforeValidator(_check_schema_version)]
    daemon: DaemonFile
    logging: LoggingFile = LoggingFile()
    notifications: NotificationsFile = NotificationsFile()
    telegram: TelegramFile | None = None
    targets: Annotated[list[TargetFile], Field(min_length=1)]
    profiles: Annotated[dict[str, ProfileFile], Field(min_length=1)]


class ProjectTargetFile(_Model):
    id: str
    env: dict[str, str] = {}

    @field_validator("id")
    @classmethod
    def _id(cls, value: str) -> str:
        return _stripped(value)

    @field_validator("env", mode="before")
    @classmethod
    def _env(cls, value: Any) -> Any:
        return _check_env(value)


class ProjectConfigFile(_Model):
    schema_version: Annotated[Literal[4], BeforeValidator(_check_schema_version)] | None = None
    targets: list[ProjectTargetFile] | None = None
    profiles: Annotated[dict[str, ProfileFile], Field(min_length=1)] | None = None
