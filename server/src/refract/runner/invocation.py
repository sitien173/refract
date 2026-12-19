"""One driver invocation: stream events feed telemetry and the stream log."""

from __future__ import annotations

import asyncio
import time
from pathlib import Path
from typing import TYPE_CHECKING, Any

from refract.config import TargetConfig
from refract.logging_setup import get_logger, log_context, redact_text
from refract.runner.drivers import STREAM_TEXT_CAP, DriverRegistry, DriverResult
from refract.runner.tokens import CONSUMPTION_KEYS, TokenCounters, counters_from
from refract.scheduling.cancel import CancelEvent
from refract.store.pool import run_db

if TYPE_CHECKING:
    from refract.remote.executor import SshExecutor
    from refract.store.database import Database

log = get_logger("execution")
_THINKING_FLUSH_S = 1.0
_TEXT_FLUSH_S = 0.15
_monotonic = time.monotonic
_CANCELLED = DriverResult("CANCELLED", "", "", "cancelled", "cancelled")


class Invocation:
    """Mixin for `TargetExecutor`: needs `self.database` and `self.drivers`."""

    database: Database
    drivers: DriverRegistry

    async def _record_stream_event(self, job_id: str, attempt: int, target: TargetConfig, event: dict[str, Any]) -> None:
        try:
            await run_db(self.database.append_stream, job_id, [{
                "attempt": attempt, "target_id": target.id, "backend": target.backend,
                "kind": str(event.get("kind", "")), "entity_id": str(event.get("entity_id", "")),
                "parent_entity_id": str(event.get("parent_entity_id", "")), "data": dict(event.get("data", {})),
                "ts": time.time_ns() // 1_000_000,
            }])
        except Exception as exc:
            log.exception("Stream persistence failed",
                          extra={"event": "stream.persistence_failed", "job_id": job_id, "error": str(exc)})

    async def _run_target_invocation(
        self, *, job_id: str, attempt: int, attempt_tokens: list[TokenCounters], target: TargetConfig, prompt: str,
        session_id: str, cwd: Path, timeout_s: int, cancel_event: CancelEvent, supports_streaming: bool,
        env: dict[str, str] | None = None, instructions: str = "", run_dir: Path | None = None,
        reasoning: str | None = None, executor: SshExecutor | None = None,
    ) -> tuple[DriverResult, bool]:
        attempt_tokens.append(TokenCounters())
        consumed_tool_activity = False
        streamed_consumption = False

        thinking: list[str] = []
        block = {"entity": None, "held": 0, "stored": 0, "overflow": False, "done": False, "flushed_at": 0.0}
        text_parts: list[str] = []
        text_block: dict[str, Any] = {"entity": None, "active": False, "flushed_at": 0.0, "timer": None}
        # Serializes stream writes, so a deadline flush cannot interleave with `consume`.
        order = asyncio.Lock()

        async def flush_thinking(*, end: bool = True) -> None:
            """Write pending thinking, redacted then capped across the block's flushes; `end` closes the block."""
            if thinking and not block["done"]:
                text = redact_text("".join(thinking))
                room = STREAM_TEXT_CAP - block["stored"]
                chunk = text[:room]
                capped = block["overflow"] or len(text) > room
                if chunk or capped:
                    data: dict[str, Any] = {"text": chunk}
                    if capped:
                        data["truncated"] = True
                    row: dict[str, Any] = {"kind": "assistant.reasoning.delta", "data": data}
                    if block["entity"] is not None:
                        row["entity_id"] = block["entity"]
                    block["stored"] += len(chunk)
                    block["done"] = capped
                    await self._record_stream_event(job_id, attempt, target, row)
            thinking.clear()
            block["held"] = 0
            block["flushed_at"] = _monotonic()
            if end:
                block.update(entity=None, stored=0, overflow=False, done=False)

        def stop_text_timer() -> None:
            timer, text_block["timer"] = text_block["timer"], None
            if timer is not None and timer is not asyncio.current_task():
                timer.cancel()

        async def text_deadline() -> None:
            """Write pending text when the batch window ends before another event arrives."""
            await asyncio.sleep(_TEXT_FLUSH_S)
            async with order:
                await flush_text(end=False)

        async def flush_text(*, end: bool = True) -> None:
            """Write pending assistant text deltas as one row; `end` closes the entity batch."""
            stop_text_timer()
            if not text_parts and not text_block["active"]:
                return
            if text_parts:
                row: dict[str, Any] = {"kind": "assistant.text.delta", "data": {"text": "".join(text_parts)}}
                if text_block["entity"] is not None:
                    row["entity_id"] = text_block["entity"]
                await self._record_stream_event(job_id, attempt, target, row)
            text_parts.clear()
            if end:
                text_block.update(entity=None, active=False, flushed_at=0.0)
            else:
                text_block["flushed_at"] = _monotonic()

        async def consume(event: dict[str, Any]) -> None:
            """Apply one stream event to telemetry and the stream log."""
            nonlocal consumed_tool_activity, streamed_consumption
            if self._is_event_kind(event, "assistant.reasoning.delta"):
                await flush_text()
                entity = event.get("entity_id")
                if block["entity"] != entity and (thinking or block["stored"]):
                    await flush_thinking()
                if block["entity"] is None and not thinking and not block["stored"]:
                    block.update(entity=entity, flushed_at=_monotonic())
                text = str(event.get("data", {}).get("text", ""))
                kept = text[: 2 * STREAM_TEXT_CAP - block["held"]]
                if len(kept) < len(text):
                    block["overflow"] = True
                thinking.append(kept)
                block["held"] += len(kept)
                if block["overflow"] or _monotonic() - block["flushed_at"] >= _THINKING_FLUSH_S:
                    await flush_thinking(end=False)
                return
            if self._is_event_kind(event, "assistant.text.delta"):
                await flush_thinking()
                entity = event.get("entity_id")
                if text_block["active"] and text_block["entity"] != entity:
                    await flush_text()
                if not text_block["active"]:
                    text_block.update(entity=entity, active=True, flushed_at=_monotonic())
                text_parts.append(str(event.get("data", {}).get("text", "")))
                if _monotonic() - text_block["flushed_at"] >= _TEXT_FLUSH_S:
                    await flush_text(end=False)
                elif text_block["timer"] is None:
                    text_block["timer"] = asyncio.create_task(text_deadline())
                return
            if not self._is_event_kind(event, "telemetry.updated"):
                await flush_thinking()
                await flush_text()
            consumed_tool_activity = consumed_tool_activity or self._is_event_kind(event, "tool.started")
            if self._is_event_kind(event, "telemetry.updated"):
                streamed_consumption = self._apply_telemetry(attempt_tokens, event) or streamed_consumption
            if supports_streaming:
                await self._record_stream_event(job_id, attempt, target, event)

        async def consume_in_order(event: dict[str, Any]) -> None:
            async with order:
                await consume(event)

        attempt_result: DriverResult | None = None
        driver_exc: BaseException | None = None
        try:
            with log_context(target_id=target.id):
                execute_kwargs: dict[str, Any] = {
                    "target": target,
                    "prompt": prompt,
                    "cwd": cwd,
                    "session_id": session_id,
                    "timeout_s": timeout_s,
                    "cancel_event": cancel_event,
                    "on_event": consume_in_order if supports_streaming else None,
                    "env": env,
                    "on_spawn": lambda pid: self._record_process_group(job_id, pid),
                    "instructions": instructions,
                    "run_dir": run_dir,
                }
                if reasoning is not None:
                    execute_kwargs["reasoning"] = reasoning
                if executor is not None:
                    execute_kwargs["executor"] = executor
                attempt_result = await self.drivers.execute(**execute_kwargs)
        except BaseException as exc:
            driver_exc = exc
            raise
        finally:
            async with order:
                await flush_thinking()
                await flush_text()
            if cancel_event.is_set() or isinstance(driver_exc, asyncio.CancelledError):
                attempt_result = _CANCELLED
            # Returned counts apply only when stream events did not already report consumption.
            if attempt_result is not None and not streamed_consumption:
                self._merge_returned_tokens(attempt_tokens, attempt_result)

        if attempt_result is None:
            attempt_result = DriverResult(
                "REQUEST_FATAL", "", "", str(driver_exc) if driver_exc else "execution_failed", "execution_error",
            )
        return attempt_result, consumed_tool_activity

    @staticmethod
    def _is_event_kind(event: Any, kind: str) -> bool:
        return isinstance(event, dict) and event.get("kind") == kind

    @staticmethod
    def _apply_telemetry(attempt_tokens: list[TokenCounters], event: dict[str, Any]) -> bool:
        """Record one telemetry event; return whether it reported consumption."""
        try:
            data = event.get("data")
            if not isinstance(data, dict):
                return False
            attempt_tokens[-1] = counters_from(data)
            return any(key in data for key in CONSUMPTION_KEYS)
        except Exception:
            log.warning("Telemetry update failed", exc_info=True)
            return False

    async def _record_process_group(self, job_id: str, pgid: int) -> None:
        try:
            await run_db(self.database.set_pgid, job_id, pgid)
        except Exception:
            log.warning("Worker process group not recorded", exc_info=True)

    @staticmethod
    def _merge_returned_tokens(attempt_tokens: list[TokenCounters], attempt_result: DriverResult) -> None:
        try:
            current = attempt_tokens[-1].as_dict()
            reported = counters_from(attempt_result.tokens or {}).as_dict()
            attempt_tokens[-1] = counters_from({**current, **{k: v for k, v in reported.items() if v is not None}})
        except Exception:
            log.warning("Ignoring malformed backend telemetry", exc_info=True)
