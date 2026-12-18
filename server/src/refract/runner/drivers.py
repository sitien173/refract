"""Backend driver registry and normalized execution results."""

from __future__ import annotations

import asyncio
import json
import shutil
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any, Literal

import coding_agent_cli
from coding_agent_cli import Outcome, Request, Result, Usage, events

from refract.config import TargetConfig, validate_target_args
from refract.config.models import RemoteHostConfig
from refract.logging_setup import get_logger, is_sensitive_key, redact_text
from refract.remote.executor import SshExecutor
from refract.remote.probe import ProbeCache
from refract.runner.tokens import TOKEN_KEYS
from refract.scheduling.cancel import CancelEvent

log = get_logger("drivers")
_DRIVERS = frozenset(coding_agent_cli.DriverRegistry().names())
_TARGET_FATAL_REQUEST_CODES = frozenset({"invalid_args", "unsupported_option", "invalid_model"})
_REQUEST_FATAL_CODES = frozenset({"bad_cwd", "invalid_prompt"})
# Target fields a backend ignored before the library, which rejects them as unsupported_option.
_IGNORED_FIELDS = {"codex": ("system_prompt",), "agy": ("reasoning", "system_prompt")}

# Appended to the result of a remote attempt whose SSH server refused the reverse tunnel.
TUNNEL_REFUSED_NOTE = (
    "Refract note: the SSH server refused the reverse tunnel, so refract ask and refract update-steps "
    "were unavailable to this worker."
)
# The error code of a remote attempt whose ssh connection dropped after the CLI started.
REMOTE_CONNECTION_LOST = "remote_connection_lost"

# Stored text fields are redacted, then capped at this many characters.
STREAM_TEXT_CAP = 20_000

type EventHandler = Callable[[dict[str, Any]], Awaitable[None]]

DriverOutcome = Literal[
    "SUCCESS",
    "RETRYABLE",
    "TARGET_FATAL",
    "REQUEST_FATAL",
    "CANCELLED",
]


@dataclass(slots=True, frozen=True)
class DriverResult:
    outcome: DriverOutcome
    session_id: str
    text: str
    error: str
    error_code: str
    model: str | None = None
    tokens: dict[str, int | None] = field(default_factory=lambda: dict.fromkeys(TOKEN_KEYS))
    cost_usd: float | None = None
    num_turns: int | None = None


def _owned_args(target: TargetConfig, *, reasoning: str | None = None) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """Return the Refract-owned flags placed before and after ``target.args``."""
    if target.backend == "claude":
        return ("--permission-mode", "bypassPermissions"), ()
    if target.backend == "agy":
        return ("--dangerously-skip-permissions",), ()
    if target.backend == "pi":
        # After user args so targets cannot disable the daemon's required non-interactive project approval.
        return (), ("--approve",)
    if target.backend == "codex":
        # The library rejects `-c` in args when Request.reasoning is set, so Refract carries the codex target
        # fields after target `args`, in the in-tree order, and they win over a conflicting `-c` entry.
        after = []
        if target.backend_profile:
            after += ["--profile", target.backend_profile]
        if target.model:
            after += ["--model", target.model]
            if target.backend_profile:
                after += ["-c", f"model={_toml_string(target.model)}"]
        effective_reasoning = target.reasoning if reasoning is None else reasoning
        if effective_reasoning:
            after += ["-c", f"model_reasoning_effort={_toml_string(effective_reasoning)}"]
        return ("--yolo",), tuple(after)
    return (), ()


def _toml_string(value: str) -> str:
    """Return ``value`` as a TOML basic string for a Codex ``-c`` override."""
    return json.dumps(value, ensure_ascii=False).replace("\x7f", "\\u007f")


# Windows limits one command line to 32,767 characters. The Codex instruction override must leave room for the rest.
CODEX_INSTRUCTION_MAX_CHARS = 28_000


class InstructionTooLongError(ValueError):
    """The escaped agent text does not fit on the backend command line."""


# The flag that carries agent and rule text for each backend; Refract owns it when a job has instruction text.
_INSTRUCTION_FLAGS = {"claude": "--append-system-prompt-file", "pi": "--append-system-prompt", "agy": "--add-dir"}


def instruction_args(backend: str, text: str, run_dir: Path) -> tuple[str, ...]:
    """Write the instruction text under `run_dir` as the backend needs it and return the argv that loads it."""
    if backend == "codex":
        value = f"developer_instructions={_toml_string(text)}"
        if len(value) > CODEX_INSTRUCTION_MAX_CHARS:
            raise InstructionTooLongError(
                f"The agent text is {len(value)} characters after TOML escaping; "
                f"the Codex limit is {CODEX_INSTRUCTION_MAX_CHARS}. Shorten the agent or its rules."
            )
        return ("-c", value)
    run_dir.mkdir(parents=True, exist_ok=True)
    if backend == "agy":
        folder = run_dir / "agy"
        folder.mkdir(exist_ok=True)
        (folder / "AGENTS.md").write_text(text, encoding="utf-8")
        return ("--add-dir", str(folder))
    path = run_dir / "instructions.md"
    path.write_text(text, encoding="utf-8")
    return (_INSTRUCTION_FLAGS[backend], str(path))


def _instruction_conflict(target: TargetConfig) -> bool:
    """True when target args already set the instruction channel that Refract owns."""
    if target.backend == "codex":
        return any(value.startswith("developer_instructions=") for value in target.args)
    flag = _INSTRUCTION_FLAGS.get(target.backend)
    return flag is not None and flag != "--add-dir" and any(value == flag or value.startswith(f"{flag}=") for value in target.args)


def _target_args(target: TargetConfig, *, reasoning: str | None = None) -> tuple[str, ...]:
    """Compile target policy into the argv Refract owns; model, reasoning, and system prompt are Request fields."""
    validate_target_args(target.id, target.backend, target.args)
    before, after = _owned_args(target, reasoning=reasoning)
    return (*before, *target.args, *after)


def _policy(target: TargetConfig, field: str) -> str | None:
    """Return a target policy field, or ``None`` when it is unset or the backend ignores it."""
    return None if field in _IGNORED_FIELDS.get(target.backend, ()) else getattr(target, field) or None


def _tokens(usage: Usage) -> dict[str, int | None]:
    return {key: getattr(usage, key) for key in TOKEN_KEYS}


def _outcome(result: Result) -> DriverOutcome:
    code = result.error.code if result.error else ""
    match result.outcome:
        case Outcome.SUCCESS:
            return "SUCCESS"
        case Outcome.CANCELLED:
            return "CANCELLED"
        case Outcome.REQUEST_FATAL if code in _REQUEST_FATAL_CODES:
            return "REQUEST_FATAL"
        case Outcome.REQUEST_FATAL if code == "context_overflow":
            return "RETRYABLE"
        case Outcome.REQUEST_FATAL | Outcome.AGENT_FATAL | Outcome.LIMIT_REACHED:
            return "TARGET_FATAL"
        case _:
            return "RETRYABLE"


def _normalize(result: Result) -> DriverResult:
    failed = result.outcome != Outcome.SUCCESS
    return DriverResult(
        outcome=_outcome(result),
        session_id=result.session_id or "",
        text=result.text,
        error=result.error.message if failed and result.error else "",
        error_code=result.error.code if failed and result.error else "",
        model=result.model,
        tokens=_tokens(result.usage),
        cost_usd=result.cost_usd,
        num_turns=result.num_turns,
    )


def redact_and_cap(value: Any, *, redact_keys: bool = False) -> tuple[Any, bool]:
    """Redact then cap every string in a JSON value; return the value and whether any string was capped.

    Each string is sliced to twice the cap first so redaction stays cheap on huge text. With ``redact_keys``,
    a dict value under a sensitive key is replaced whole.
    """
    if isinstance(value, str):
        text = redact_text(value[: 2 * STREAM_TEXT_CAP])
        return text[:STREAM_TEXT_CAP], len(value) > 2 * STREAM_TEXT_CAP or len(text) > STREAM_TEXT_CAP
    if isinstance(value, list):
        pairs = [redact_and_cap(item, redact_keys=redact_keys) for item in value]
        return [item for item, _ in pairs], any(capped for _, capped in pairs)
    if isinstance(value, dict):
        out: dict[Any, Any] = {}
        capped = False
        for key, item in value.items():
            if redact_keys and isinstance(key, str) and is_sensitive_key(key):
                out[key] = "[REDACTED]"
                continue
            out[key], item_capped = redact_and_cap(item, redact_keys=redact_keys)
            capped = capped or item_capped
        return out, capped
    return value, False


def _event_dict(event: Any) -> dict[str, Any] | None:
    """Convert a library event to the stored stream row, or ``None`` for events Refract does not store."""
    data: dict[str, Any]
    match event:
        case events.TextDelta():
            kind, data = event.kind, {"text": event.text}
        case events.MessageStarted() | events.MessageCompleted():
            kind, data = event.kind, {}
        case events.ToolStarted():
            tool_input, capped = redact_and_cap(event.input, redact_keys=True)
            kind, data = event.kind, {"tool": event.tool, "activity": event.activity, "input": tool_input}
            if capped:
                data["truncated"] = True
        case events.ToolCompleted():
            kind, data = event.kind, {"status": event.status}
            if event.output is not None:
                data["output"], capped = redact_and_cap(event.output)
                if capped:
                    data["truncated"] = True
        case events.ReasoningDelta():
            kind, data = event.kind, {"text": event.text}
        case events.FileChanged():
            path, capped = redact_and_cap(event.path)
            kind, data = event.kind, {"path": path, "change": event.change}
            if capped:
                data["truncated"] = True
        case events.Notice():
            level = event.code if event.code in ("error", "warning") else "info"
            message, capped = redact_and_cap(event.message)
            kind, data = event.kind, {"level": level, "message": message}
            if capped:
                data["truncated"] = True
        case events.UsageUpdated():
            kind, data = "telemetry.updated", _tokens(event.usage)
        case _:
            return None
    row: dict[str, Any] = {"kind": kind}
    if event.entity_id is not None:
        row["entity_id"] = event.entity_id
    row["data"] = data
    return row


async def _mirror_cancel(source: CancelEvent, target: asyncio.Event) -> None:
    """Set ``target`` once the thread-safe ``source`` is set."""
    await source.wait_async()
    target.set()


class DriverRegistry:
    def __init__(self) -> None:
        self._capability_cache: dict[str, bool] = {}
        self.probes = ProbeCache()

    @staticmethod
    def available(target: TargetConfig) -> bool:
        return shutil.which(target.backend) is not None

    def remote_available(self, target: TargetConfig, remote: RemoteHostConfig) -> bool:
        """The last probe of `remote` found the backend and the local ssh client exists."""
        probe = self.probes.cached(remote, target.backend)
        return shutil.which("ssh") is not None and probe is not None and probe.present

    async def supports_structured_streaming(
        self, target: TargetConfig, cancel_event: CancelEvent | None = None, remote: RemoteHostConfig | None = None,
    ) -> bool:
        """Pre-execution capability check for structured streaming, cached per executable path once known.

        On a remote host the cached probe answers: the library streams every backend it finds.
        """
        if remote is not None:
            return (await self.probes.backend_available(remote, target.backend))[0]
        resolved = shutil.which(target.backend)
        if resolved is None:
            return False
        if resolved in self._capability_cache:
            return self._capability_cache[resolved]
        probe = asyncio.create_task(coding_agent_cli.check(target.backend))
        watcher = asyncio.create_task(_mirror_cancel(cancel_event, asyncio.Event())) if cancel_event else None
        try:
            await asyncio.wait([probe, *([watcher] if watcher else [])], return_when=asyncio.FIRST_COMPLETED)
            if not probe.done():
                return False
            capabilities = probe.result()
        finally:
            if watcher:
                watcher.cancel()
            if not probe.done():
                probe.cancel()
                await asyncio.gather(probe, return_exceptions=True)
        if capabilities.structured_streaming is None:
            return False
        self._capability_cache[resolved] = capabilities.structured_streaming
        return capabilities.structured_streaming

    async def execute(
        self,
        *,
        target: TargetConfig,
        prompt: str,
        cwd: Path,
        session_id: str,
        timeout_s: int,
        cancel_event: CancelEvent,
        on_event: EventHandler | None = None,
        env: dict[str, str] | None = None,
        on_spawn: Callable[[int], Awaitable[None]] | None = None,
        instructions: str = "",
        run_dir: Path | None = None,
        reasoning: str | None = None,
        executor: SshExecutor | None = None,
    ) -> DriverResult:
        effective_reasoning = target.reasoning if reasoning is None else reasoning
        try:
            args = _target_args(target, reasoning=effective_reasoning)
            if instructions:
                if _instruction_conflict(target):
                    raise ValueError(f"Target {target.id!r} args set the agent instruction channel that Refract owns")
                if run_dir is None:
                    raise ValueError("Instruction text needs a run directory")
                args = (*args, *instruction_args(target.backend, instructions, run_dir))
        except InstructionTooLongError as exc:
            return DriverResult(
                outcome="REQUEST_FATAL", session_id=session_id, text="", error=str(exc), error_code="agent_invalid",
            )
        except ValueError as exc:
            return DriverResult(
                outcome="TARGET_FATAL",
                session_id=session_id,
                text="",
                error=str(exc),
                error_code="invalid_args",
            )
        if target.backend not in _DRIVERS:
            return DriverResult(
                outcome="TARGET_FATAL",
                session_id=session_id,
                text="",
                error=f"Unsupported backend: {target.backend}",
                error_code="invalid_args",
            )
        request_reasoning = (
            None
            if target.backend == "codex" or "reasoning" in _IGNORED_FIELDS.get(target.backend, ())
            else effective_reasoning or None
        )
        request = Request(
            driver=target.backend,
            prompt=prompt,
            cwd=cwd,
            session_id=session_id or None,
            model=None if target.backend == "codex" else target.model or None,
            reasoning=request_reasoning,
            system_prompt=_policy(target, "system_prompt"),
            args=args,
            env=env or {},
            timeout_s=timeout_s or None,
        )

        async def forward(event: Any) -> None:
            row = _event_dict(event)
            if row is not None and on_event is not None:
                await on_event(row)

        cancel = asyncio.Event()
        mirror = asyncio.create_task(_mirror_cancel(cancel_event, cancel))
        try:
            result = await coding_agent_cli.run(
                request, on_event=forward, cancel=cancel, on_spawn=on_spawn, executor=executor,
            )
        finally:
            mirror.cancel()
        if executor is not None and executor.failure is not None:
            # An ssh failure says nothing about the backend: it is transient, and replay safe only before the run.
            code = REMOTE_CONNECTION_LOST if executor.started else "remote_unreachable"
            return DriverResult("RETRYABLE", result.session_id or "", result.text, str(executor.failure), code)
        normalized = _normalize(result)
        if executor is not None and executor.tunnel_refused:
            text = f"{normalized.text}\n\n{TUNNEL_REFUSED_NOTE}" if normalized.text else TUNNEL_REFUSED_NOTE
            normalized = replace(normalized, text=text)
        return normalized


__all__ = ["REMOTE_CONNECTION_LOST", "TUNNEL_REFUSED_NOTE", "DriverOutcome", "DriverRegistry", "DriverResult", "instruction_args"]
