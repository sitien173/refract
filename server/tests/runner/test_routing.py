"""Route order: provider map, quota gate, strategies, and the Router that applies them once per job."""

from __future__ import annotations

import asyncio
import logging
import threading
from dataclasses import replace
from datetime import UTC, datetime, timedelta

import pytest

from refract.config import TargetConfig, TargetSelection
from refract.config.models import RemoteHostConfig
from refract.runner import routing
from refract.runner.planning import ExecutionPlan
from refract.scheduling.cancel import CancelEvent

NOW = datetime(2026, 1, 1, 12, 0, tzinfo=UTC)
_REAL_READ_PROVIDER = routing.read_provider
Demotion = routing.Demotion


def _plan(
    *backends: tuple[str, str], strategy: str = "quota-first", environment: tuple[str, ...] = (),
    profile: str = "balanced", agent: str = "impl",
    weights: tuple[tuple[str, int], ...] = (),
) -> ExecutionPlan:
    targets = tuple(TargetConfig(id=target_id, backend=backend) for target_id, backend in backends)
    selection = TargetSelection(tuple(target.id for target in targets), strategy=strategy, weights=weights)
    return ExecutionPlan(
        profile, agent, selection, targets, environment_targets=environment,
    )


def _reading(*windows: tuple[float, str | None], status: str = "ok", stale: bool = False) -> dict:
    return {
        "id": "x", "label": "X", "status": status, "stale": stale, "fetched_at": None, "hint": "",
        "windows": [
            {"id": f"w{index}", "label": "w", "used_percent": used, "window_minutes": 300, "resets_at": resets}
            for index, (used, resets) in enumerate(windows)
        ],
    }


def test_gateable_targets_map_backends_to_providers_and_skip_pi_and_environment_targets() -> None:
    plan = _plan(("c", "claude"), ("x", "codex"), ("g", "agy"), ("p", "pi"), ("e", "claude"), environment=("e",))
    assert routing.gateable_targets(plan) == {"c": "claude", "x": "codex", "g": "antigravity"}


@pytest.mark.parametrize(
    ("reading", "expected"),
    [
        (_reading((95, None)), 95),
        (_reading((94.9, None)), None),
        (_reading((10, None), (97.5, None)), 97.5),
        (_reading((99, None), status="error"), None),
        (_reading((99, None), status="disabled"), None),
        (_reading((99, None), stale=True), None),
        (_reading(), None),
        (_reading((99, (NOW - timedelta(minutes=1)).isoformat())), None),
        (_reading((99, (NOW + timedelta(minutes=1)).isoformat())), 99),
        (_reading((99, "not a date")), 99),
        (_reading((99, None), (96, (NOW - timedelta(hours=1)).isoformat())), 99),
        (_reading((99, (NOW - timedelta(hours=1)).isoformat()), (96, None)), 96),
        (_reading((99, "2025-12-31T00:00:00")), None),
        (_reading((99, "2026-01-02T00:00:00")), 99),
        (_reading((99, "2025-12-31T00:00:00Z")), None),
    ],
    ids=[
        "at-threshold", "below-threshold", "highest-window", "error-status", "disabled-status", "stale",
        "no-windows", "past-reset-ignored", "future-reset-counts", "unparsable-reset-counts",
        "other-window-counts-highest", "expired-window-skipped", "naive-past-is-utc", "naive-future-is-utc",
        "z-suffix-past",
    ],
)
def test_gate_percent_applies_the_status_stale_and_reset_rules(reading: dict, expected: float | None) -> None:
    assert routing.gate_percent(reading, 95, NOW) == expected


def _order(strategy: str, targets, *, sticky: str = "", fresh: bool = True, counter: int = 0, gated=None, providers=None):
    default_providers = {target: "claude" for target in targets}
    return routing.order_targets(
        strategy, targets, sticky=sticky, fresh=fresh, counter=counter,
        providers=default_providers if providers is None else providers, gated=gated or {},
    )


def test_quota_first_keeps_configured_order_without_a_gated_provider() -> None:
    assert _order("quota-first", ("a", "b", "c")) == (("a", "b", "c"), ())


@pytest.mark.parametrize("fresh", [True, False], ids=["fresh", "not-fresh"])
def test_quota_first_puts_the_sticky_target_first_for_every_job(fresh: bool) -> None:
    order, moved = _order("quota-first", ("a", "b", "c"), sticky="c", fresh=fresh)
    assert (order, moved) == (("c", "a", "b"), ())


def test_quota_first_ignores_a_sticky_target_outside_the_list() -> None:
    assert _order("quota-first", ("a", "b"), sticky="z")[0] == ("a", "b")


def test_quota_first_demotes_gated_targets_stably() -> None:
    providers = {"a": "codex", "b": "claude", "c": "codex", "d": "claude"}
    order, moved = _order("quota-first", ("a", "b", "c", "d"), providers=providers, gated={"codex": 97.0})
    assert order == ("b", "d", "a", "c")
    assert moved == (Demotion("a", "codex", 97.0), Demotion("c", "codex", 97.0))


def test_quota_first_demotes_a_gated_sticky_target() -> None:
    providers = {"a": "claude", "b": "codex"}
    order, moved = _order("quota-first", ("a", "b"), sticky="b", fresh=False, providers=providers, gated={"codex": 99.0})
    assert order == ("a", "b")
    assert moved == (Demotion("b", "codex", 99.0),)


def test_gate_never_moves_a_target_without_a_provider() -> None:
    providers = {"a": "claude"}
    order, moved = _order("quota-first", ("p", "a"), providers=providers, gated={"claude": 99.0})
    assert order == ("p", "a")
    assert moved == (Demotion("a", "claude", 99.0),)


def test_gate_keeps_order_when_every_target_is_gated() -> None:
    order, moved = _order("quota-first", ("a", "b"), gated={"claude": 98.0})
    assert order == ("a", "b")
    assert [item.target for item in moved] == ["a", "b"]


@pytest.mark.parametrize(
    ("counter", "expected"),
    [(0, ("a", "b", "c")), (1, ("b", "c", "a")), (2, ("c", "a", "b")), (3, ("a", "b", "c")), (7, ("b", "c", "a"))],
)
def test_round_robin_rotates_the_configured_order_by_counter_modulo(counter: int, expected: tuple[str, ...]) -> None:
    assert _order("round-robin", ("a", "b", "c"), counter=counter)[0] == expected


def test_round_robin_ignores_the_sticky_target_on_a_fresh_job() -> None:
    assert _order("round-robin", ("a", "b", "c"), sticky="c", fresh=True, counter=1)[0] == ("b", "c", "a")


def test_round_robin_puts_the_sticky_target_first_on_a_not_fresh_job() -> None:
    order, _ = _order("round-robin", ("a", "b", "c"), sticky="b", fresh=False, counter=2)
    assert order == ("b", "a", "c")


def test_round_robin_rotates_when_a_not_fresh_job_has_no_sticky_target() -> None:
    assert _order("round-robin", ("a", "b", "c"), sticky="", fresh=False, counter=1)[0] == ("b", "c", "a")


def test_round_robin_applies_the_gate_after_the_rotation() -> None:
    providers = {"a": "claude", "b": "codex", "c": "claude"}
    order, _ = _order("round-robin", ("a", "b", "c"), counter=1, providers=providers, gated={"codex": 96.0})
    assert order == ("c", "a", "b")


@pytest.mark.parametrize(
    ("strategy", "sticky", "fresh", "expected"),
    [
        ("round-robin", "", True, True),
        ("round-robin", "b", True, True),
        ("round-robin", "", False, True),
        ("round-robin", "z", False, True),
        ("round-robin", "b", False, False),
        ("quota-first", "", True, False),
        ("quota-first", "b", False, False),
    ],
)
def test_counter_advances_only_for_a_round_robin_rotation(strategy: str, sticky: str, fresh: bool, expected: bool) -> None:
    assert routing.advances_counter(strategy, ("a", "b"), sticky=sticky, fresh=fresh) is expected



@pytest.fixture(autouse=True)
def _real_quota_read(monkeypatch: pytest.MonkeyPatch):
    """Undo the suite-wide disabled read so these tests drive the Router with fake readings.

    Returns the read the suite-wide fixture installed, for the test that checks it.
    """
    suite_read = routing.read_provider
    monkeypatch.setattr(routing, "read_provider", _REAL_READ_PROVIDER)
    return suite_read


class FakeReader:
    """A quota reader that returns canned readings and records every call with its thread."""

    def __init__(self, readings: dict[str, dict] | None = None, *, raises: bool = False) -> None:
        self.readings = readings or {}
        self.raises = raises
        self.calls: list[tuple[str, threading.Thread]] = []
        self.remotes: list[RemoteHostConfig | None] = []

    def __call__(self, provider: str, remote: RemoteHostConfig | None = None) -> dict:
        self.calls.append((provider, threading.current_thread()))
        self.remotes.append(remote)
        if self.raises:
            raise RuntimeError("token abc123 rejected")
        return self.readings.get(provider, _reading(status="disabled"))

    @property
    def providers(self) -> list[str]:
        return sorted(provider for provider, _thread in self.calls)


FULL = _reading((99, None))


async def _route(router, plan, *, sticky: str = "", fresh: bool = True, threshold: int = 95, job_id: str = "job-1",
                 cancel_event: CancelEvent | None = None, remote: RemoteHostConfig | None = None):
    return await router.route(
        job_id=job_id, plan=plan, agent=plan.agent, sticky=sticky, fresh=fresh, threshold=threshold,
        cancel_event=cancel_event or CancelEvent(), remote=remote,
    )


@pytest.mark.asyncio
async def test_quota_first_starts_on_the_second_target_when_the_first_provider_is_gated() -> None:
    reader = FakeReader({"codex": FULL})
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    assert await _route(routing.Router(reader), plan) == ("claude-b", "codex-a")


@pytest.mark.asyncio
async def test_router_gates_at_the_threshold_it_is_given() -> None:
    reader = FakeReader({"codex": _reading((80, None))})
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    assert await _route(routing.Router(reader), plan, threshold=95) == ("codex-a", "claude-b")
    assert await _route(routing.Router(reader), plan, threshold=80) == ("claude-b", "codex-a")


@pytest.mark.asyncio
async def test_router_without_a_reader_keeps_the_base_order() -> None:
    plan = _plan(("a", "claude"), ("b", "claude"))
    assert await _route(routing.Router(None), plan, sticky="b") == ("b", "a")


@pytest.mark.asyncio
async def test_three_fresh_round_robin_jobs_start_on_three_different_targets() -> None:
    router = routing.Router(FakeReader())
    plan = _plan(("a", "claude"), ("b", "codex"), ("c", "agy"), strategy="round-robin")
    starts = [(await _route(router, plan))[0] for _ in range(4)]
    assert starts == ["a", "b", "c", "a"]


@pytest.mark.asyncio
async def test_not_fresh_round_robin_job_starts_on_its_sticky_target_and_leaves_the_counter() -> None:
    router = routing.Router(FakeReader())
    plan = _plan(("a", "claude"), ("b", "codex"), ("c", "agy"), strategy="round-robin")
    assert await _route(router, plan, sticky="b", fresh=False) == ("b", "a", "c")
    assert await _route(router, plan, sticky="b", fresh=False) == ("b", "a", "c")
    assert (await _route(router, plan))[0] == "a"
    assert (await _route(router, plan))[0] == "b"


@pytest.mark.asyncio
async def test_round_robin_counters_are_kept_per_profile_and_agent() -> None:
    router = routing.Router(None)
    base = (("a", "claude"), ("b", "claude"))
    worker = _plan(*base, strategy="round-robin")
    reviewer = _plan(*base, strategy="round-robin", agent="review")
    other_profile = _plan(*base, strategy="round-robin", profile="fast")
    assert (await _route(router, worker))[0] == "a"
    assert (await _route(router, reviewer))[0] == "a"
    assert (await _route(router, other_profile))[0] == "a"
    assert (await _route(router, worker))[0] == "b"


@pytest.mark.asyncio
async def test_a_new_router_starts_its_counters_at_zero() -> None:
    plan = _plan(("a", "claude"), ("b", "claude"), strategy="round-robin")
    first = routing.Router(None)
    await _route(first, plan)
    assert (await _route(routing.Router(None), plan))[0] == "a"


@pytest.mark.asyncio
async def test_a_reader_that_raises_keeps_the_configured_order_and_logs_one_warning(caplog) -> None:
    caplog.set_level(logging.DEBUG, logger="refract")
    reader = FakeReader(raises=True)
    plan = _plan(("a", "claude"), ("p", "pi"))
    assert await _route(routing.Router(reader), plan) == ("a", "p")
    warnings = [record for record in caplog.records if record.levelno == logging.WARNING]
    assert len(warnings) == 1
    assert "abc123" not in caplog.text


@pytest.mark.asyncio
async def test_a_failing_provider_does_not_stop_the_gate_for_another_provider() -> None:
    class Mixed(FakeReader):
        def __call__(self, provider: str, remote: RemoteHostConfig | None = None) -> dict:
            if provider == "claude":
                raise RuntimeError("boom")
            return super().__call__(provider)

    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    assert await _route(routing.Router(Mixed({"codex": FULL})), plan) == ("claude-b", "codex-a")


@pytest.mark.asyncio
async def test_a_one_target_plan_makes_no_reader_call() -> None:
    reader = FakeReader({"claude": FULL})
    assert await _route(routing.Router(reader), _plan(("a", "claude"))) == ("a",)
    assert reader.calls == []


@pytest.mark.asyncio
async def test_router_reads_each_provider_once_and_skips_pi_and_environment_targets() -> None:
    reader = FakeReader()
    plan = _plan(("a", "claude"), ("b", "claude"), ("c", "codex"), ("p", "pi"), ("e", "agy"), environment=("e",))
    await _route(routing.Router(reader), plan)
    assert reader.providers == ["claude", "codex"]


@pytest.mark.asyncio
async def test_router_reads_no_provider_when_every_target_shares_one_provider() -> None:
    reader = FakeReader({"claude": FULL})
    assert await _route(routing.Router(reader), _plan(("a", "claude"), ("b", "claude"))) == ("a", "b")
    assert reader.calls == []


@pytest.mark.asyncio
async def test_router_reads_no_provider_when_no_target_can_be_gated() -> None:
    reader = FakeReader()
    await _route(routing.Router(reader), _plan(("p", "pi"), ("e", "claude"), environment=("e",)))
    assert reader.calls == []


@pytest.mark.asyncio
async def test_router_reads_providers_in_parallel() -> None:
    barrier = threading.Barrier(2, timeout=5)

    class Meeting(FakeReader):
        def __call__(self, provider: str, remote: RemoteHostConfig | None = None) -> dict:
            barrier.wait()
            return super().__call__(provider)

    plan = _plan(("a", "claude"), ("b", "codex"))
    assert await _route(routing.Router(Meeting()), plan) == ("a", "b")


@pytest.mark.asyncio
async def test_router_reads_off_the_loop_and_off_the_database_executor() -> None:
    reader = FakeReader()
    await _route(routing.Router(reader), _plan(("a", "claude"), ("b", "codex")))
    threads = [thread for _provider, thread in reader.calls]
    assert threads
    assert all(thread is not threading.main_thread() for thread in threads)
    assert all(not thread.name.startswith("refract-db") for thread in threads)


@pytest.mark.asyncio
async def test_a_cancel_during_the_reads_returns_none_and_leaves_the_counter() -> None:
    started, release = threading.Event(), threading.Event()

    class Slow(FakeReader):
        def __call__(self, provider: str, remote: RemoteHostConfig | None = None) -> dict:
            started.set()
            release.wait(5)
            return super().__call__(provider)

    cancel_event = CancelEvent()
    router = routing.Router(Slow())
    plan = _plan(("a", "claude"), ("p", "pi"), strategy="round-robin")
    job = asyncio.create_task(_route(router, plan, cancel_event=cancel_event))
    assert await asyncio.to_thread(started.wait, 2), "the reader never started"
    cancel_event.set()
    try:
        assert await asyncio.wait_for(job, 2) is None
    finally:
        release.set()
        await asyncio.sleep(0.05)
    assert (await _route(routing.Router(None), plan))[0] == "a"
    assert (await _route(router, plan))[0] == "a"


@pytest.mark.asyncio
async def test_router_logs_one_routing_order_event_with_the_moved_targets(caplog) -> None:
    caplog.set_level(logging.DEBUG, logger="refract")
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"), agent="review")
    await _route(routing.Router(FakeReader({"codex": _reading((97, None), (40, None))})), plan, job_id="job-7")
    records = [record for record in caplog.records if getattr(record, "event", "") == "routing.order"]
    assert len(records) == 1
    record = records[0]
    assert record.levelno == logging.INFO
    assert (record.job_id, record.profile, record.agent, record.strategy) == (
        "job-7", "balanced", "review", "quota-first")
    assert record.order == ["claude-b", "codex-a"]
    assert record.moved == [{"target": "codex-a", "provider": "codex", "used_percent": 97.0}]


def test_the_suite_replaces_the_router_quota_read_with_a_disabled_entry(_real_quota_read) -> None:
    reading = _real_quota_read(lambda _provider: _reading((99, None)), "codex")
    assert reading["status"] == "disabled"


def test_contract_daemon_environment_turns_quota_probes_off(tmp_path) -> None:
    from tests.contract.conftest import ContractDaemon

    assert ContractDaemon(tmp_path).env().get("REFRACT_QUOTA_PROBE") == "0"


@pytest.mark.asyncio
async def test_a_cancel_set_before_routing_returns_none_without_a_read_or_a_count() -> None:
    reader = FakeReader()
    cancel_event = CancelEvent()
    cancel_event.set()
    router = routing.Router(reader)
    plan = _plan(("a", "claude"), ("b", "codex"), strategy="round-robin")
    assert await _route(router, plan, cancel_event=cancel_event) is None
    assert reader.calls == []
    assert (await _route(router, plan))[0] == "a"


async def _resume_gated(router, plan, target_id: str, *, threshold: int = 95, job_id: str = "job-1",
                        cancel_event: CancelEvent | None = None, remote: RemoteHostConfig | None = None):
    return await router.resume_gated(job_id, plan, target_id, threshold, cancel_event or CancelEvent(), remote=remote)


@pytest.mark.asyncio
async def test_resume_gated_is_true_for_a_gated_provider_and_reads_only_that_provider() -> None:
    reader = FakeReader({"codex": FULL, "claude": FULL})
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    assert await _resume_gated(routing.Router(reader), plan, "codex-a") is True
    assert reader.providers == ["codex"]


@pytest.mark.asyncio
async def test_resume_gated_is_false_for_an_ungated_provider() -> None:
    reader = FakeReader({"codex": _reading((80, None))})
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    assert await _resume_gated(routing.Router(reader), plan, "codex-a") is False
    assert reader.providers == ["codex"]


@pytest.mark.asyncio
async def test_resume_gated_uses_the_threshold_it_is_given() -> None:
    reader = FakeReader({"codex": _reading((80, None))})
    plan = _plan(("codex-a", "codex"))
    router = routing.Router(reader)
    assert await _resume_gated(router, plan, "codex-a", threshold=95) is False
    assert await _resume_gated(router, plan, "codex-a", threshold=80) is True


@pytest.mark.asyncio
@pytest.mark.parametrize("reading", [
    _reading((99, None), status="error"), _reading((99, None), stale=True), _reading((99, None), status="disabled"),
], ids=["error-status", "stale", "disabled"])
async def test_resume_gated_is_false_for_a_reading_that_gate_percent_ignores(reading: dict) -> None:
    assert await _resume_gated(routing.Router(FakeReader({"codex": reading})), _plan(("a", "codex")), "a") is False


@pytest.mark.asyncio
async def test_resume_gated_is_false_when_the_reader_raises() -> None:
    reader = FakeReader(raises=True)
    assert await _resume_gated(routing.Router(reader), _plan(("a", "claude"), ("b", "claude")), "a") is False
    assert reader.providers == ["claude"]


@pytest.mark.asyncio
async def test_resume_gated_runs_for_a_plan_with_one_target() -> None:
    assert await _resume_gated(routing.Router(FakeReader({"claude": FULL})), _plan(("a", "claude")), "a") is True


@pytest.mark.asyncio
async def test_resume_gated_is_false_without_a_read_for_an_environment_target() -> None:
    reader = FakeReader({"claude": FULL})
    plan = _plan(("a", "claude"), ("b", "claude"), environment=("a",))
    assert await _resume_gated(routing.Router(reader), plan, "a") is False
    assert reader.calls == []


@pytest.mark.asyncio
async def test_resume_gated_is_false_without_a_read_for_a_pi_target() -> None:
    reader = FakeReader({"claude": FULL})
    assert await _resume_gated(routing.Router(reader), _plan(("p", "pi"), ("b", "claude")), "p") is False
    assert reader.calls == []


@pytest.mark.asyncio
async def test_resume_gated_is_false_without_a_reader() -> None:
    assert await _resume_gated(routing.Router(None), _plan(("a", "claude")), "a") is False


@pytest.mark.asyncio
async def test_resume_gated_is_false_for_a_target_outside_the_plan() -> None:
    reader = FakeReader({"claude": FULL})
    assert await _resume_gated(routing.Router(reader), _plan(("a", "claude")), "missing") is False
    assert reader.calls == []


@pytest.mark.asyncio
async def test_resume_gated_reads_off_the_loop_and_off_the_database_executor() -> None:
    reader = FakeReader()
    await _resume_gated(routing.Router(reader), _plan(("a", "claude")), "a")
    threads = [thread for _provider, thread in reader.calls]
    assert threads
    assert all(thread is not threading.main_thread() for thread in threads)
    assert all(not thread.name.startswith("refract-db") for thread in threads)


@pytest.mark.asyncio
async def test_a_cancel_during_the_resume_read_returns_none() -> None:
    started, release = threading.Event(), threading.Event()

    class Slow(FakeReader):
        def __call__(self, provider: str, remote: RemoteHostConfig | None = None) -> dict:
            started.set()
            release.wait(5)
            return super().__call__(provider)

    cancel_event = CancelEvent()
    check = asyncio.create_task(_resume_gated(
        routing.Router(Slow({"claude": FULL})), _plan(("a", "claude")), "a", cancel_event=cancel_event,
    ))
    assert await asyncio.to_thread(started.wait, 2), "the reader never started"
    cancel_event.set()
    try:
        assert await asyncio.wait_for(check, 2) is None
    finally:
        release.set()
        await asyncio.sleep(0.05)


@pytest.mark.asyncio
async def test_resume_gated_logs_one_event_only_when_it_gates(caplog) -> None:
    caplog.set_level(logging.DEBUG, logger="refract")
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    router = routing.Router(FakeReader({"codex": _reading((97, None), (40, None)), "claude": _reading((10, None))}))
    assert await _resume_gated(router, plan, "claude-b", job_id="job-8") is False
    assert [r for r in caplog.records if getattr(r, "event", "") == "routing.resume_gated"] == []
    assert await _resume_gated(router, plan, "codex-a", job_id="job-8") is True
    records = [r for r in caplog.records if getattr(r, "event", "") == "routing.resume_gated"]
    assert len(records) == 1
    record = records[0]
    assert record.levelno == logging.INFO
    assert (record.job_id, record.target, record.provider, record.used_percent) == ("job-8", "codex-a", "codex", 97.0)


@pytest.mark.parametrize("strategy", ["quota-balanced", "weighted", "least-active"])
@pytest.mark.parametrize(
    ("fresh", "gated", "expected"),
    [
        (False, {}, ("c", "a", "b")),
        (True, {}, ("a", "b", "c")),
        (False, {"codex": 99.0}, ("a", "b", "c")),
    ],
    ids=["sticky-first", "fresh-ignores-sticky", "gate-demotes-sticky"],
)
def test_new_strategies_apply_the_sticky_rule_before_the_gate(
    strategy: str, fresh: bool, gated: dict[str, float], expected: tuple[str, ...],
) -> None:
    order, _ = routing.order_targets(
        strategy, ("a", "b", "c"), sticky="c", fresh=fresh, counter=1,
        providers={"c": "codex"}, gated=gated, randbelow=lambda _stop: 0,
    )
    assert order == expected


@pytest.mark.asyncio
@pytest.mark.parametrize("fresh", [True, False], ids=["usage-first", "sticky-first"])
async def test_quota_balanced_ranks_counted_usage_and_keeps_ties_in_configured_order(
    fresh: bool, caplog: pytest.LogCaptureFixture,
) -> None:
    reader = FakeReader({
        "claude": _reading((5, None), (60, None)),
        "codex": _reading((98, "2025-12-31T00:00:00Z"), (20, None)),
    })
    plan = _plan(
        ("pi", "pi"), ("high", "claude"), ("low-z", "codex"), ("low-a", "codex"),
        strategy="quota-balanced",
    )
    expected = ("low-z", "low-a", "high", "pi") if fresh else ("pi", "low-z", "low-a", "high")
    caplog.set_level(logging.INFO, logger="refract")
    assert await _route(routing.Router(reader), plan, sticky="pi", fresh=fresh) == expected
    records = [record for record in caplog.records if getattr(record, "event", "") == "routing.order"]
    assert [(record.strategy, record.order) for record in records] == [("quota-balanced", list(expected))]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "unusable", [_reading((1, None), status="error"), _reading((1, None), stale=True)],
    ids=["failed", "stale"],
)
async def test_quota_balanced_puts_targets_without_usage_last(unusable: dict) -> None:
    reader = FakeReader({"claude": unusable, "codex": _reading((20, None)), "antigravity": _reading((1, None))})
    plan = _plan(
        ("pi", "pi"), ("env", "agy"), ("no-usage", "claude"), ("known", "codex"),
        strategy="quota-balanced", environment=("env",),
    )
    assert await _route(routing.Router(reader), plan) == ("known", "pi", "env", "no-usage")
    assert reader.providers == ["claude", "codex"]


@pytest.mark.asyncio
@pytest.mark.parametrize("backend", ["pi", "claude"], ids=["pi", "env"])
async def test_quota_balanced_reads_one_provider_when_some_targets_are_not_gateable(backend: str) -> None:
    reader = FakeReader({"claude": _reading((20, None))})
    plan = _plan(
        ("other", backend), ("known", "claude"), strategy="quota-balanced",
        environment=("other",) if backend == "claude" else (),
    )
    assert await _route(routing.Router(reader), plan) == ("known", "other")
    assert reader.providers == ["claude"]


@pytest.mark.asyncio
async def test_quota_balanced_puts_gated_targets_last_in_usage_order() -> None:
    reader = FakeReader({"claude": FULL, "codex": _reading((96, None)), "antigravity": _reading((20, None))})
    plan = _plan(
        ("high", "claude"), ("lower", "codex"), ("pi", "pi"), ("known", "agy"),
        strategy="quota-balanced",
    )
    assert await _route(routing.Router(reader), plan) == ("known", "pi", "lower", "high")


@pytest.mark.asyncio
@pytest.mark.parametrize("reader", [None, FakeReader()], ids=["no-reader", "no-usage"])
async def test_quota_balanced_keeps_configured_order_without_any_usage(reader: FakeReader | None) -> None:
    plan = _plan(("z", "claude"), ("a", "codex"), ("pi", "pi"), strategy="quota-balanced")
    assert await _route(routing.Router(reader), plan) == ("z", "a", "pi")


@pytest.mark.asyncio
@pytest.mark.parametrize("targets", [(("a", "claude"),), (("a", "claude"), ("b", "claude"))])
async def test_quota_balanced_skips_the_probe_when_every_target_shares_one_provider(
    targets: tuple[tuple[str, str], ...],
) -> None:
    reader = FakeReader({"claude": FULL})
    plan = _plan(*targets, strategy="quota-balanced")
    assert await _route(routing.Router(reader), plan) == plan.selection.targets
    assert reader.calls == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("ticket", "expected"),
    [
        (0, ("a", "b", "c", "d")),
        (1, ("a", "b", "c", "d")),
        (2, ("b", "a", "c", "d")),
        (4, ("b", "a", "c", "d")),
        (5, ("c", "a", "b", "d")),
        (6, ("d", "a", "b", "c")),
        (7, ("d", "a", "b", "c")),
    ],
)
async def test_weighted_draw_uses_ticket_ranges_and_leaves_the_rest_in_configured_order(
    ticket: int, expected: tuple[str, ...],
) -> None:
    draws: list[int] = []

    def randbelow(stop: int) -> int:
        draws.append(stop)
        return ticket

    plan = _plan(
        ("a", "pi"), ("b", "pi"), ("c", "pi"), ("d", "pi"), strategy="weighted",
        weights=(("d", 2), ("removed", 100), ("a", 2), ("b", 3)),
    )
    assert await _route(routing.Router(None, randbelow=randbelow), plan, sticky="d") == expected
    assert draws == [8]


@pytest.mark.asyncio
async def test_weighted_one_remaining_target_never_draws() -> None:
    def randbelow(_stop: int) -> int:
        pytest.fail("A one-target route must not draw a ticket")

    plan = _plan(("a", "pi"), strategy="weighted", weights=(("removed", 10),))
    assert await _route(routing.Router(None, randbelow=randbelow), plan) == ("a",)


@pytest.mark.asyncio
@pytest.mark.parametrize("fresh", [True, False], ids=["weighted-pick", "sticky-without-draw"])
async def test_weighted_gate_runs_after_the_first_target_is_picked(
    fresh: bool, caplog: pytest.LogCaptureFixture,
) -> None:
    draws: list[int] = []

    def randbelow(stop: int) -> int:
        draws.append(stop)
        return 2

    plan = _plan(("a", "codex"), ("b", "pi"), ("c", "codex"), ("d", "pi"), strategy="weighted")
    router = routing.Router(FakeReader({"codex": FULL}), randbelow=randbelow)
    caplog.set_level(logging.INFO, logger="refract")
    expected = ("b", "d", "c", "a")
    assert await _route(router, plan, sticky="c", fresh=fresh) == expected
    assert draws == ([4] if fresh else [])
    records = [record for record in caplog.records if getattr(record, "event", "") == "routing.order"]
    assert [(record.strategy, record.order) for record in records] == [("weighted", list(expected))]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("fresh", "gated", "expected"),
    [(True, False, ("zero", "tie-z", "tie-a", "busy")), (False, True, ("tie-a", "tie-z", "busy", "zero"))],
    ids=["load-first", "sticky-first-with-gate"],
)
async def test_least_active_sorts_by_load_ratio_and_keeps_ties_in_configured_order(
    fresh: bool, gated: bool, expected: tuple[str, ...], caplog: pytest.LogCaptureFixture,
) -> None:
    plan = _plan(
        ("busy", "pi"), ("tie-z", "pi"), ("tie-a", "pi"), ("zero", "codex"), strategy="least-active",
    )
    plan = replace(plan, targets=tuple(
        replace(target, max_concurrency=capacity)
        for target, capacity in zip(plan.targets, (2, 8, 4, 1), strict=True)
    ))
    counts = {"busy": 1, "tie-z": 2, "tie-a": 1, "zero": 0}

    def load(target_id: str) -> int:
        return counts[target_id]

    reader = FakeReader({"codex": FULL}) if gated else None
    router = routing.Router(reader, load=load)
    caplog.set_level(logging.INFO, logger="refract")
    assert await _route(router, plan, sticky="tie-a", fresh=fresh) == expected
    records = [record for record in caplog.records if getattr(record, "event", "") == "routing.order"]
    assert [(record.strategy, record.order) for record in records] == [("least-active", list(expected))]


@pytest.mark.asyncio
@pytest.mark.parametrize("targets", [(("z", "pi"), ("a", "pi")), (("z", "pi"),)])
async def test_least_active_keeps_configured_order_without_a_load_reader(
    targets: tuple[tuple[str, str], ...],
) -> None:
    plan = _plan(*targets, strategy="least-active")
    assert await _route(routing.Router(None), plan) == plan.selection.targets


@pytest.mark.asyncio
async def test_router_gates_remote_targets_only_when_the_remote_probes_quotas() -> None:
    reader = FakeReader({"codex": FULL})
    plan = _plan(("codex-a", "codex"), ("claude-b", "claude"))
    off, on = RemoteHostConfig("homepc"), RemoteHostConfig("homepc", enable_quota_probe=True)
    assert await _route(routing.Router(reader), plan, remote=off) == ("codex-a", "claude-b")
    assert await _resume_gated(routing.Router(reader), plan, "codex-a", remote=off) is False
    assert reader.calls == []
    assert await _route(routing.Router(reader), plan, remote=on) == ("claude-b", "codex-a")
    assert await _resume_gated(routing.Router(reader), plan, "codex-a", remote=on) is True
    assert reader.remotes and all(remote is on for remote in reader.remotes)
