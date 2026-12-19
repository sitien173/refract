"""Route order for one job: a strategy picks the base order and the quota gate demotes full providers."""

from __future__ import annotations

import asyncio
import random
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any

from refract.config.models import RemoteHostConfig
from refract.logging_setup import get_logger
from refract.runner.planning import ExecutionPlan
from refract.scheduling.cancel import CancelEvent
from refract.store.pool import run_sync

log = get_logger("routing")

QuotaReader = Callable[[str, RemoteHostConfig | None], Mapping[str, Any]]
# A reader bound to one project location.
LocatedReader = Callable[[str], Mapping[str, Any]]
ROUND_ROBIN = "round-robin"
# `pi` has no quota provider, so its targets are never gated.
PROVIDER_BY_BACKEND: Mapping[str, str] = {"claude": "claude", "codex": "codex", "agy": "antigravity"}


@dataclass(slots=True, frozen=True)
class Demotion:
    """A target the quota gate moved behind the ungated targets."""

    target: str
    provider: str
    used_percent: float


def gateable_targets(plan: ExecutionPlan) -> dict[str, str]:
    """Map each target the gate may move to its quota provider; env targets bring their own login."""
    providers: dict[str, str] = {}
    for target_id in plan.selection.targets:
        provider = PROVIDER_BY_BACKEND.get(plan.target(target_id).backend)
        if provider is not None and target_id not in plan.environment_targets:
            providers[target_id] = provider
    return providers


def _reset_has_passed(resets_at: object, now: datetime) -> bool:
    """True only when `resets_at` parses and lies in the past; a naive time counts as UTC."""
    if not isinstance(resets_at, str):
        return False
    try:
        reset = datetime.fromisoformat(resets_at)
    except ValueError:
        return False
    return (reset if reset.tzinfo else reset.replace(tzinfo=UTC)) < now


def _used_percent(window: object, now: datetime) -> float | None:
    """The window's usage, or None when the window is malformed or has reset."""
    if not isinstance(window, Mapping):
        return None
    used = window.get("used_percent")
    if isinstance(used, bool) or not isinstance(used, int | float):
        return None
    return None if _reset_has_passed(window.get("resets_at"), now) else float(used)


def usage_percent(reading: Mapping[str, Any], now: datetime) -> float | None:
    """The highest counted window usage for a usable reading, else None."""
    if reading.get("status") != "ok" or reading.get("stale"):
        return None
    windows = reading.get("windows")
    if not isinstance(windows, Sequence) or isinstance(windows, str):
        return None
    counted = [used for window in windows if (used := _used_percent(window, now)) is not None]
    return max(counted, default=None)


def gate_percent(reading: Mapping[str, Any], threshold: int, now: datetime) -> float | None:
    """The highest counted window usage when the provider is gated, else None."""
    highest = usage_percent(reading, now)
    return highest if highest is not None and highest >= threshold else None


def _uses_sticky(strategy: str, targets: Sequence[str], *, sticky: str, fresh: bool) -> bool:
    return strategy == "quota-first" or (not fresh and sticky in targets)


def advances_counter(strategy: str, targets: Sequence[str], *, sticky: str, fresh: bool) -> bool:
    """True when the job rotates the round-robin order, so the Router counts it."""
    return strategy == ROUND_ROBIN and not _uses_sticky(strategy, targets, sticky=sticky, fresh=fresh)


def _base_order(
    strategy: str, targets: Sequence[str], *, sticky: str, fresh: bool, counter: int,
    usage: Mapping[str, float] | None, weights: tuple[tuple[str, int], ...],
    randbelow: Callable[[int], int], load_ratios: Mapping[str, float] | None,
) -> tuple[str, ...]:
    sticky_first = _uses_sticky(strategy, targets, sticky=sticky, fresh=fresh) and sticky in targets
    if strategy == ROUND_ROBIN and not sticky_first:
        offset = counter % len(targets)
        return (*targets[offset:], *targets[:offset])
    if strategy == "quota-balanced" and usage:
        targets = sorted(targets, key=lambda target: (target not in usage, usage.get(target, 0.0)))
    elif strategy == "least-active" and load_ratios:
        targets = sorted(targets, key=load_ratios.__getitem__)
    if sticky_first:
        return (sticky, *(target for target in targets if target != sticky))
    if strategy == "weighted" and len(targets) > 1:
        configured_weights = dict(weights)
        target_weights = [configured_weights.get(target, 1) for target in targets]
        ticket = randbelow(sum(target_weights))
        for index, weight in enumerate(target_weights):
            if ticket < weight:
                return (targets[index], *targets[:index], *targets[index + 1:])
            ticket -= weight
    return tuple(targets)


def order_targets(
    strategy: str, targets: Sequence[str], *, sticky: str, fresh: bool, counter: int,
    providers: Mapping[str, str], gated: Mapping[str, float], usage: Mapping[str, float] | None = None,
    weights: tuple[tuple[str, int], ...] = (), randbelow: Callable[[int], int] = random.randrange,
    load_ratios: Mapping[str, float] | None = None,
) -> tuple[tuple[str, ...], tuple[Demotion, ...]]:
    """Apply the strategy, then move targets of gated providers behind the others, keeping each group's order."""
    base = _base_order(
        strategy, targets, sticky=sticky, fresh=fresh, counter=counter, usage=usage,
        weights=weights, randbelow=randbelow, load_ratios=load_ratios,
    )
    moved = tuple(
        Demotion(target, providers[target], gated[providers[target]])
        for target in base if providers.get(target) in gated
    )
    demoted = {item.target for item in moved}
    return (*(target for target in base if target not in demoted), *(item.target for item in moved)), moved


def read_provider(reader: LocatedReader, provider: str) -> Mapping[str, Any]:
    """Seam for the Router's quota read; tests replace it so no probe runs."""
    return reader(provider)


class Router:
    """Computes each job's target order once, at job start, and owns the round-robin counters."""

    def __init__(
        self, reader: QuotaReader | None, *, load: Callable[[str], int] | None = None,
        randbelow: Callable[[int], int] = random.randrange,
    ) -> None:
        self._reader = reader
        self._load = load
        self._randbelow = randbelow
        self._counters: dict[tuple[str, str], int] = {}
        # A cancelled job stops waiting for its reads, but the worker threads finish; keep their tasks alive.
        self._reads: set[asyncio.Task[Mapping[str, Any] | None]] = set()

    async def route(
        self, job_id: str, plan: ExecutionPlan, agent: str, sticky: str, fresh: bool, threshold: int,
        cancel_event: CancelEvent, *, remote: RemoteHostConfig | None = None,
    ) -> tuple[str, ...] | None:
        """Return the order the job tries its targets in, or None when the job is cancelled before or during the reads.

        A remote project gets a quota gate only when its remote probes quotas on the host.
        """
        if cancel_event.is_set():
            return None
        targets = plan.selection.targets
        reader = self._located_reader(remote)
        providers = gateable_targets(plan) if len(targets) > 1 and reader is not None else {}
        if len(providers) == len(targets) and len(set(providers.values())) == 1:
            # One provider for every target: a gate would move the whole list and keep its order, so skip the probe.
            providers = {}
        readings = await self._read_all(reader, set(providers.values()), cancel_event) if reader else {}
        if readings is None:
            return None
        # No await from here to the counter write, so concurrent jobs never share an offset.
        now = datetime.now(UTC)
        gated = {
            provider: percent for provider, reading in readings.items()
            if reading is not None and (percent := gate_percent(reading, threshold, now)) is not None
        }
        strategy = plan.selection.strategy
        usage: dict[str, float] = {}
        if strategy == "quota-balanced":
            provider_usage = {
                provider: percent for provider, reading in readings.items()
                if reading is not None and (percent := usage_percent(reading, now)) is not None
            }
            usage = {
                target: provider_usage[provider] for target, provider in providers.items()
                if provider in provider_usage
            }
        load_ratios = None
        if strategy == "least-active" and self._load is not None and len(targets) > 1:
            load_ratios = {
                target: self._load(target) / plan.target(target).max_concurrency for target in targets
            }
        key = (plan.profile, plan.agent)
        counter = self._counters.get(key, 0)
        order, moved = order_targets(
            strategy, targets, sticky=sticky, fresh=fresh, counter=counter, providers=providers, gated=gated,
            usage=usage, weights=plan.selection.weights, randbelow=self._randbelow, load_ratios=load_ratios,
        )
        if advances_counter(strategy, targets, sticky=sticky, fresh=fresh):
            self._counters[key] = counter + 1
        log.info("Job route order computed", extra={
            "event": "routing.order", "job_id": job_id, "profile": plan.profile, "agent": agent,
            "strategy": strategy, "order": list(order),
            "moved": [{"target": item.target, "provider": item.provider, "used_percent": item.used_percent}
                      for item in moved],
        })
        return order

    async def resume_gated(
        self, job_id: str, plan: ExecutionPlan, target_id: str, threshold: int, cancel_event: CancelEvent,
        *, remote: RemoteHostConfig | None = None,
    ) -> bool | None:
        """Whether the quota gate blocks a resume on `target_id`; None when the job is cancelled during the read."""
        provider = gateable_targets(plan).get(target_id)
        reader = self._located_reader(remote)
        if reader is None or provider is None:
            return False
        readings = await self._read_all(reader, {provider}, cancel_event)
        if readings is None:
            return None
        reading = readings[provider]
        percent = None if reading is None else gate_percent(reading, threshold, datetime.now(UTC))
        if percent is None:
            return False
        log.info("Resume blocked by the quota gate", extra={
            "event": "routing.resume_gated", "job_id": job_id, "target": target_id, "provider": provider,
            "used_percent": percent,
        })
        return True

    def _located_reader(self, remote: RemoteHostConfig | None) -> LocatedReader | None:
        """The reader for the project location, or None when no quota gate applies there."""
        reader = self._reader
        if reader is None or (remote is not None and not remote.enable_quota_probe):
            return None
        return lambda provider: reader(provider, remote)

    async def _read_all(
        self, reader: LocatedReader, providers: set[str], cancel_event: CancelEvent,
    ) -> dict[str, Mapping[str, Any] | None] | None:
        """Read every provider in parallel; None when the cancel event fires before all reads finish."""
        if not providers:
            return {}
        reads = {provider: asyncio.create_task(self._read(reader, provider)) for provider in sorted(providers)}
        for task in reads.values():
            self._reads.add(task)
            task.add_done_callback(self._reads.discard)
        finished = asyncio.gather(*reads.values())
        cancelled = asyncio.create_task(cancel_event.wait_async())
        try:
            await asyncio.wait((finished, cancelled), return_when=asyncio.FIRST_COMPLETED)
        finally:
            cancelled.cancel()
            await asyncio.gather(cancelled, return_exceptions=True)
        if cancel_event.is_set() or not finished.done():
            return None
        return dict(zip(reads, finished.result(), strict=True))

    async def _read(self, reader: LocatedReader, provider: str) -> Mapping[str, Any] | None:
        """One provider reading on the default executor; a failed read leaves the provider ungated."""
        try:
            return await run_sync(read_provider, reader, provider)
        except Exception as exc:  # noqa: BLE001 - quota reader boundary: any failure means not gated
            log.warning("Quota read failed; the provider is not gated", extra={
                "event": "routing.quota_read_failed", "provider": provider, "error_type": type(exc).__name__,
            })
            return None
