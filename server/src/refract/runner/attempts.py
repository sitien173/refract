"""The attempt loop: each attempt holds its target resources in its own `AsyncExitStack`.

`execute` walks targets in order. On one target, `_run_target` runs attempts until the first matching row of the
DESIGN.md attempt table (`replay.next_step`) says to stop, retry, start a fresh session, resume, or fall back to the
next target. A resume runs the failed attempt's own backend conversation once on the same target with `RESUME_PROMPT`,
after a quota check. No retry, fresh session, resume, or fallback follows it. An attempt's semaphore and probe are
released before the next attempt starts. The session lock is not taken here: `JobRunner` holds it for the whole job,
across every attempt and fallback.
The last attempt stays `running`; the job's terminal commit closes it with the job state.
"""

from __future__ import annotations

import asyncio
import hashlib
import time
from collections.abc import Callable
from contextlib import AsyncExitStack
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any

from refract.config import DaemonConfig, TargetConfig
from refract.config.models import RemoteHostConfig
from refract.logging_setup import get_logger
from refract.models import ProjectView
from refract.remote.executor import SshExecutor
from refract.remote.paths import parse_remote_path
from refract.runner.agy_catalog import clear_cache_on_error
from refract.runner.drivers import REMOTE_CONNECTION_LOST, DriverRegistry, DriverResult
from refract.runner.instructions import STEPS_INSTRUCTION, agy_session_dir, remove_run_dir
from refract.runner.invocation import Invocation
from refract.runner.outcomes import attempt_outcome, failure_kind
from refract.runner.planning import ExecutionPlan, target_execution_key
from refract.runner.replay import RESUME_PROMPT, Attempt, next_step, replay_safe
from refract.runner.routing import QuotaReader, Router
from refract.runner.targets import TargetPool
from refract.runner.tokens import TokenCounters
from refract.scheduling.cancel import CancelEvent
from refract.store.database import Database
from refract.store.pool import run_db, run_on, run_sync

log = get_logger("execution")
_CANCELLED = DriverResult("CANCELLED", "", "", "cancelled", "cancelled")


def _effective_reasoning(plan: ExecutionPlan, target: TargetConfig) -> str:
    return plan.selection.reasoning or target.reasoning


def _invocation_target(plan: ExecutionPlan, target: TargetConfig) -> TargetConfig:
    variant = plan.model_overrides.get(target.id)
    return replace(target, model=variant) if variant else target


@dataclass(slots=True, frozen=True)
class TargetExecutionResult:
    """The last attempt of a job: its result and outcome, and the next target when the job ends unrecovered."""

    result: DriverResult
    target_id: str
    target_key: str = ""
    outcome: dict[str, Any] = field(default_factory=dict)
    session_key: str = ""
    scoped_session: str = ""
    next_target: str | None = None


@dataclass(slots=True)
class _Job:
    """State one `execute` call carries across its attempts."""

    id: str
    project: ProjectView
    agent: str
    session: str
    plan: ExecutionPlan
    prompt: str
    cwd: Path
    cancel_event: CancelEvent
    fresh: bool
    order: tuple[str, ...]
    started_at: float
    remote: RemoteHostConfig | None = None
    fresh_used: bool = False
    resume_used: bool = False
    attempts: int = 0
    tried: set[str] = field(default_factory=set)
    last: TargetExecutionResult | None = None


@dataclass(slots=True, frozen=True)
class _Segment:
    """One target the job runs on: its keys and bound environment."""

    target: TargetConfig
    target_key: str
    session_target_key: str
    scoped_session: str
    bound_env: dict[str, str]


@dataclass(slots=True)
class _Finished:
    result: DriverResult
    counters: TokenCounters | None
    duration_ms: int
    attempt_id: int | None
    streams: bool
    tool_started: bool
    replay_safe: bool
    held_probe: bool


class TargetExecutor(Invocation, TargetPool):
    def __init__(
        self, config: DaemonConfig, database: Database, drivers: DriverRegistry,
        *, ask_registry: Any = None, quota_reader: QuotaReader | None = None,
        environment_resolver: Callable[[ProjectView, str], tuple[dict[str, str], str]] | None = None,
    ) -> None:
        super().__init__(config, database, drivers)
        self.ask_registry = ask_registry
        self.environment_resolver = environment_resolver
        self.router = Router(quota_reader, load=lambda target_id: self._target_active.get(target_id, 0))

    async def execute(
        self, *, job_id: str, project: ProjectView, agent: str, session: str, plan: ExecutionPlan, prompt: str,
        cwd: Path, cancel_event: CancelEvent, fresh: bool = False,
    ) -> TargetExecutionResult:
        if not plan.selection.targets:
            return self._unavailable()
        backends = {plan.target(target_id).backend for target_id in plan.selection.targets}
        remote = await self.drivers.probes.host_for(self.config, project.root, backends) if parse_remote_path(project.root) else None
        sticky = "" if cancel_event.is_set() else await run_db(self.database.sticky_target, project.id, session, agent)
        order = await self.router.route(job_id, plan, agent, sticky, fresh, self.config.quota_threshold_percent, cancel_event, quotas=remote is None)
        if order is None:
            return TargetExecutionResult(_CANCELLED, "", outcome=self._outcome(_CANCELLED, None, None))
        job = _Job(job_id, project, agent, session, plan, prompt, cwd, cancel_event, fresh, order,
                   time.monotonic(), remote, fresh_used=fresh)
        while True:
            remaining = tuple(target_id for target_id in order if target_id not in job.tried)
            target, _ = await run_on(self.database.executor, self._select_target, remaining, plan, job_id, remote)
            if target is None:
                return job.last or self._unavailable(self.drivers.probes.reasons(remote, (plan.target(t).backend for t in remaining)) if remote else "")
            job.tried.add(target.id)
            finished = await self._run_target(job, target)
            if finished is not None:
                return finished

    def _unavailable(self, reason: str = "") -> TargetExecutionResult:
        result = DriverResult("REQUEST_FATAL", "", "", f"No admissible target: {reason}" if reason else "No admissible target", "circuit_open")
        return TargetExecutionResult(result, "", outcome=self._outcome(result, None, None, circuit_open=True))

    @classmethod
    def _configuration_failure(
        cls, target: TargetConfig, target_key: str, message: str, attempt_tokens: list[TokenCounters] | None = None,
    ) -> TargetExecutionResult:
        result = DriverResult("REQUEST_FATAL", "", "", message, "configuration_error")
        return TargetExecutionResult(result, target.id, target_key,
                                     cls._outcome(result, target, None, attempt_tokens=attempt_tokens))

    async def _resolve_environment(
        self, project: ProjectView, target: TargetConfig, target_key: str, job_id: str,
    ) -> tuple[dict[str, str], str] | TargetExecutionResult:
        """Return the bound env and its opaque revision, or a configuration failure after releasing the probe."""
        if self.environment_resolver is None:
            await self._release_probe(target_key, job_id)
            return self._configuration_failure(target, target_key, "Target environment configuration is unavailable")
        try:
            bound_env, revision_context = await run_sync(self.environment_resolver, project, target.id)
            return bound_env, hashlib.sha256((project.id + revision_context).encode()).hexdigest()[:20]
        except asyncio.CancelledError:
            await self._release_probe(target_key, job_id)
            raise
        except Exception:  # noqa: BLE001 - resolver boundary converts any failure to configuration_error
            await self._release_probe(target_key, job_id)
            return self._configuration_failure(target, target_key, "Target environment configuration is invalid")

    async def _run_target(self, job: _Job, target: TargetConfig) -> TargetExecutionResult | None:
        """Run attempts on one target; None means the job falls back to the next target."""
        target_key = target_execution_key(target, job.remote.name if job.remote else "")
        try:
            return await self._attempts_on(job, target, target_key)
        except BaseException as exc:
            self._attach_outcome(exc, _invocation_target(job.plan, target), int((time.monotonic() - job.started_at) * 1000))
            raise

    async def _attempts_on(self, job: _Job, target: TargetConfig, target_key: str) -> TargetExecutionResult | None:
        bound_env: dict[str, str] = {}
        session_target_key, scoped_session = target_key, job.session
        if target.id in job.plan.environment_targets:
            resolved = await self._resolve_environment(job.project, target, target_key, job.id)
            if isinstance(resolved, TargetExecutionResult):
                return resolved
            bound_env, revision = resolved
            session_target_key = f"{target_key}:env:{revision}"
            scoped_session = f"{job.session}:env:{revision}"
        health = await run_db(self.database.target_health, target_key)
        segment = _Segment(target, target_key, session_target_key, scoped_session, bound_env)
        held_probe = health.get("probe_job_id") == job.id
        probe_open = held_probe

        async def release_probe() -> None:
            nonlocal probe_open
            if probe_open:
                probe_open = False
                await self._release_probe(target_key, job.id)

        reason: str = "fallback" if len(job.tried) > 1 else "initial"
        retries_done = 0
        session_id = ""
        async with AsyncExitStack() as target_scope:
            target_scope.push_async_callback(release_probe)
            session_id = await self._prepare_session(
                job.project, scoped_session, job.agent, session_target_key, job.fresh,
            )
            while True:
                async with AsyncExitStack() as attempt_scope:
                    attempt_scope.push_async_callback(release_probe)
                    if not await self._enter_capacity(attempt_scope, target, job.cancel_event):
                        return self._cancelled(_invocation_target(job.plan, target), target_key)
                    if reason == "fresh_session":
                        session_id = ""
                    finished = await self._attempt(job, segment, session_id, reason, held_probe)
                    result = finished.result
                    attempt = Attempt(result.outcome, self._failure_kind(result), result.error_code, result.error,
                                      finished.replay_safe, result.session_id, finished.streams)
                    remaining = tuple(target_id for target_id in job.order if target_id not in job.tried)
                    eligible = await run_on(self.database.executor, self.eligible_targets, remaining, job.plan, job.remote)
                    step = next_step(
                        attempt, policy=target.retry, retries_done=retries_done, fresh_used=job.fresh_used,
                        target_remains=bool(eligible), cancelled=job.cancel_event.is_set(),
                        resume_used=job.resume_used,
                    )
                    last = self._last_result(job, segment, finished, None if step else (eligible or [None])[0])
                    job.last = last
                    if step is None or step == "fallback":
                        await self._record_health(job, segment, finished)
                if step == "resume":
                    gated = await self.router.resume_gated(
                        job.id, job.plan, target.id, self.config.quota_threshold_percent, job.cancel_event, quotas=job.remote is None,
                    )
                    if gated is None:
                        return self._cancelled(_invocation_target(job.plan, target), target_key)
                    if gated:
                        step = None
                        last = self._last_result(job, segment, finished, (eligible or [None])[0])
                        job.last = last
                        await self._record_health(job, segment, finished)
                if step in {"retry", "fresh_session", "resume"}:
                    # Each attempt owns the probe it runs under: take the target's admission again.
                    admitted, held_probe = await run_on(
                        self.database.executor, self.readmit_target, target, job.plan, job.id, job.remote,
                    )
                    probe_open = held_probe
                    if not admitted:
                        step = next_step(
                            attempt, policy=target.retry, retries_done=target.retry.attempts, fresh_used=True,
                            target_remains=bool(eligible), cancelled=job.cancel_event.is_set(),
                            resume_used=job.resume_used or step == "resume",
                        )
                        last = self._last_result(job, segment, finished, None if step else (eligible or [None])[0])
                        job.last = last
                        await self._record_health(job, segment, finished)
                if step is not None and finished.attempt_id is not None:
                    await run_db(
                        self.database.finish_attempt, finished.attempt_id, "failed",
                        failure_kind=attempt.failure_kind, replay_safe=finished.replay_safe,
                        model=last.outcome["model"], duration_ms=finished.duration_ms,
                        tokens=last.outcome["tokens"],
                    )
                if step is None:
                    return last
                if step == "fallback":
                    return None
                retries_done += step == "retry"
                job.fresh_used = job.fresh_used or step == "fresh_session"
                if step == "resume":
                    session_id = result.session_id
                    job.resume_used = True
                reason = step

    async def _prepare_session(
        self, project: ProjectView, session: str, agent: str, target_key: str, fresh: bool,
    ) -> str:
        if fresh:
            return ""
        return await run_db(self.database.session, project.id, session, agent, target_key)

    def _last_result(
        self, job: _Job, segment: _Segment, finished: _Finished, next_target: str | None,
    ) -> TargetExecutionResult:
        counters = [finished.counters] if finished.counters is not None else []
        outcome = self._outcome(
            finished.result, _invocation_target(job.plan, segment.target), finished.duration_ms,
            replay_safe=finished.replay_safe, attempt_tokens=counters,
        )
        return TargetExecutionResult(
            finished.result, segment.target.id, segment.target_key, outcome, segment.session_target_key,
            segment.scoped_session, next_target,
        )

    async def _record_health(self, job: _Job, segment: _Segment, finished: _Finished) -> None:
        result = finished.result
        if result.outcome == "SUCCESS":
            await run_db(
                self.database.record_target_success, segment.target_key, self.config.breaker_base_cooldown_s, job.id,
            )
            if not job.fresh:
                await run_db(
                    self.database.store_session, project_id=job.project.id, session=segment.scoped_session,
                    agent=job.agent, target_key=segment.session_target_key, backend_session_id=result.session_id,
                )
        elif not finished.tool_started:
            # A failure after a tool ran says nothing about the target's health.
            await self._update_target_health(result, segment.target_key, finished.held_probe, job.id)

    def _cancelled(self, target: TargetConfig, target_key: str) -> TargetExecutionResult:
        return TargetExecutionResult(_CANCELLED, target.id, target_key, self._outcome(_CANCELLED, target, None))

    async def _enter_capacity(self, stack: AsyncExitStack, target: TargetConfig, cancel_event: CancelEvent) -> bool:
        """Take one slot of the target's semaphore for the attempt; `stack` gives it back."""
        semaphore = self._target_semaphores.setdefault(target.id, asyncio.Semaphore(target.max_concurrency))
        self._target_users[target.id] = self._target_users.get(target.id, 0) + 1
        self._target_active.setdefault(target.id, 0)
        stack.callback(self._release_capacity, target.id)
        if not await self._acquire_target(semaphore, cancel_event):
            return False
        stack.callback(semaphore.release)
        self._target_active[target.id] += 1
        stack.callback(self._decrement_active, target.id)
        return True

    def _decrement_active(self, target_id: str) -> None:
        if target_id in self._target_active:
            self._target_active[target_id] -= 1

    async def _start_attempt(
        self, job_id: str, target: TargetConfig, plan: ExecutionPlan, agent: str, session_id: str,
        attempt_number: int, cancel_event: CancelEvent, reason: str = "initial", reasoning: str = "", remote: RemoteHostConfig | None = None,
    ) -> tuple[int | None, float, bool]:
        attempt_id = await run_db(
            self.database.begin_attempt, job_id, target.id, reason, reasoning, new_session=not session_id,
        )
        started_at = time.monotonic()
        log.info("Target attempt started", extra={"event": "target.attempt_started", "job_id": job_id, "target_id": target.id, "profile": plan.profile, "agent": agent, "attempt": attempt_number, "reason": reason, "timeout_s": plan.selection.timeout_s, "resumed_session": bool(session_id)})
        probed = await self.drivers.supports_structured_streaming(target, cancel_event, *((remote,) if remote else ()))
        return attempt_id, started_at, probed

    async def _attempt(
        self, job: _Job, segment: _Segment, session_id: str, reason: str, held_probe: bool,
    ) -> _Finished:
        """Run one attempt and return its facts; a failure of the attempt itself propagates with its outcome."""
        target = segment.target
        run_target = _invocation_target(job.plan, target)
        effective_reasoning = _effective_reasoning(job.plan, target)
        job.attempts += 1
        number = job.attempts
        try:
            attempt_id, started_at, streams = await self._start_attempt(
                job.id, target, job.plan, job.agent, session_id, number, job.cancel_event, reason, effective_reasoning, job.remote,
            )
        except BaseException as exc:
            self._attach_outcome(exc, run_target, int((time.monotonic() - job.started_at) * 1000))
            raise
        counters: list[TokenCounters] = []
        result: DriverResult | None = None
        tool_started = False
        driver_exc: BaseException | None = None
        try:
            ask_env = self._issue_ask_env(job.id, job.plan, started_at, attempt_id=attempt_id)
            instructions = STEPS_INSTRUCTION if ask_env is not None else ""
            if job.cancel_event.is_set():
                result = _CANCELLED
            else:
                run_dir = self.config.home / "runs" / job.id / str(number)
                if target.backend == "agy":
                    run_dir = agy_session_dir(self.config.home, job.project.id, segment.scoped_session, job.agent, segment.session_target_key)
                executor = SshExecutor(job.remote, f"{job.id}-{number}", address.path, probes=self.drivers.probes, reverse_port=self.config.port if ask_env else None, run_dir=run_dir) if job.remote and (address := parse_remote_path(job.project.root)) else None
                try:
                    result, tool_started = await self._run_target_invocation(
                        job_id=job.id, attempt=number, attempt_tokens=counters, target=run_target,
                        prompt=RESUME_PROMPT if reason == "resume" else job.prompt,
                        session_id=session_id, cwd=job.cwd, timeout_s=job.plan.selection.timeout_s,
                        cancel_event=job.cancel_event, supports_streaming=streams,
                        env={**segment.bound_env, **(ask_env or {}), "REFRACT_JOB_ID": job.id},
                        instructions=instructions, run_dir=run_dir,
                        reasoning=None if target.backend == "agy" else (effective_reasoning or None), executor=executor,
                    )
                finally:
                    remove_run_dir(run_dir)
        except BaseException as exc:  # noqa: BLE001 - captured and re-raised as primary_exc in finally
            driver_exc = exc
        finally:
            revoke_exc: BaseException | None = None
            try:
                self._revoke_ask_token(job.id)
            except BaseException as exc:  # noqa: BLE001 - captured and re-raised as primary_exc in finally
                revoke_exc = exc
            if job.cancel_event.is_set() or isinstance(driver_exc, asyncio.CancelledError):
                result = _CANCELLED
            rec_exc: BaseException | None = None
            try:
                await self._record_attempt_finished(job.id, number, target, streams, result, driver_exc,
                                                    job.cancel_event)
            except BaseException as exc:  # noqa: BLE001 - captured and re-raised as primary_exc in finally
                rec_exc = exc
            self._log_attempt_finished(job, target, number, started_at, result, driver_exc)
            primary_exc = driver_exc or rec_exc or revoke_exc
            if primary_exc is not None:
                self._attach_outcome(
                    primary_exc, run_target, int((time.monotonic() - job.started_at) * 1000),
                    attempt_tokens=counters,
                )
                raise primary_exc
        asked = attempt_id is not None and await run_db(self.database.attempt_asked_question, attempt_id)
        result = result or DriverResult("REQUEST_FATAL", "", "", "execution_failed", "execution_error")
        if reason == "resume" and result.outcome == "SUCCESS" and not result.session_id:
            # The driver kept the conversation but did not report its ID again; a fresh job stores this one.
            result = replace(result, session_id=session_id)
        clear_cache_on_error(target.backend, result.outcome, result.error)
        return _Finished(
            result, counters[-1] if counters else None, int((time.monotonic() - started_at) * 1000), attempt_id,
            streams, tool_started,
            replay_safe(streams=streams, tool_started=tool_started, asked_question=asked) and result.error_code != REMOTE_CONNECTION_LOST,
            held_probe,
        )

    def _issue_ask_env(
        self, job_id: str, plan: ExecutionPlan, started_at: float, *, attempt_id: int | None = None
    ) -> dict[str, str] | None:
        if self.ask_registry is None:
            return None
        token = self.ask_registry.issue_token(
            job_id, agent_timeout_s=plan.selection.timeout_s, started_at=started_at, attempt_id=attempt_id
        )
        return {
            "REFRACT_ASK_URL": f"http://{self.config.host}:{self.config.port}/ask",
            "REFRACT_ASK_TOKEN": token,
            "REFRACT_ASK_TIMEOUT_S": str(self.config.ask_timeout_s),
        }

    def _revoke_ask_token(self, job_id: str) -> None:
        if self.ask_registry is not None:
            self.ask_registry.revoke_token(job_id)

    @staticmethod
    def _log_attempt_finished(
        job: _Job, target: TargetConfig, attempt_number: int, started_at: float, result: DriverResult | None,
        driver_exc: BaseException | None,
    ) -> None:
        if driver_exc is not None and result is None:
            result = DriverResult("REQUEST_FATAL", "", "", str(driver_exc), "execution_error")
        if result is not None:
            log.info("Target attempt finished", extra={
                "event": "target.attempt_finished", "job_id": job.id, "target_id": target.id,
                "agent": job.agent, "attempt": attempt_number, "outcome": result.outcome,
                "error_code": result.error_code, "duration_ms": int((time.monotonic() - started_at) * 1000),
            })

    async def _record_attempt_finished(
        self, job_id: str, attempt: int, target: TargetConfig, supports_streaming: bool,
        result: DriverResult | None, driver_exc: BaseException | None, cancel_event: CancelEvent,
    ) -> None:
        if not supports_streaming:
            return
        if result is None:
            result = DriverResult("REQUEST_FATAL", "", "", str(driver_exc) if driver_exc else "execution_failed",
                                  "execution_error")
        status = (
            "cancelled" if cancel_event.is_set() or result.outcome == "CANCELLED"
            else ("succeeded" if result.outcome == "SUCCESS" else "failed")
        )
        data: dict[str, Any] = {"status": status, "outcome": result.outcome, "error_code": result.error_code}
        if result.cost_usd is not None:
            data["cost_usd"] = result.cost_usd
        if result.num_turns is not None:
            data["num_turns"] = result.num_turns
        await self._record_stream_event(job_id, attempt, target, {"kind": "attempt.finished", "data": data})

    @classmethod
    def _attach_outcome(
        cls, exc: BaseException, target: TargetConfig | None, duration_ms: int | None,
        *, attempt_tokens: list[TokenCounters] | None = None,
    ) -> None:
        if hasattr(exc, "_refract_outcome"):
            return
        cancelled = isinstance(exc, asyncio.CancelledError)
        result = DriverResult(
            "CANCELLED" if cancelled else "REQUEST_FATAL", "", "", "cancelled" if cancelled else str(exc),
            "cancelled" if cancelled else "execution_error",
        )
        try:
            setattr(exc, "_refract_outcome", cls._outcome(result, target, duration_ms, attempt_tokens=attempt_tokens))  # noqa: B010 - dynamic attribute on BaseException
        except (AttributeError, TypeError):
            pass

    # The classification lives in `outcomes`; callers keep reaching it through the executor.
    _failure_kind = staticmethod(failure_kind)
    _outcome = staticmethod(attempt_outcome)
