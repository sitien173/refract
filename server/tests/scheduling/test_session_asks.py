from __future__ import annotations

import asyncio

import pytest

from refract.scheduling.hub import Hub
from refract.scheduling.session_asks import (
    SessionAskClosed,
    SessionAskInvalid,
    SessionAskRegistry,
)

QUESTIONS = [
    {
        "question": "Which color?",
        "header": "Color",
        "options": [
            {"label": "Red", "description": "warm"},
            {"label": "Blue", "description": "cool"},
        ],
        "multiSelect": False,
    },
    {
        "question": "Which sizes?",
        "header": "Size",
        "options": [
            {"label": "S", "description": "small"},
            {"label": "M", "description": "medium"},
            {"label": "L", "description": "large"},
        ],
        "multiSelect": True,
    },
]


class Clock:
    def __init__(self) -> None:
        self.now = 1000.0

    def __call__(self) -> float:
        return self.now


def _registry(timeout_s: int = 600) -> tuple[SessionAskRegistry, Clock, Hub]:
    clock = Clock()
    hub = Hub()
    return SessionAskRegistry(hub, timeout_s=timeout_s, clock=clock), clock, hub


def _question(registry: SessionAskRegistry, session_id: str = "s1"):
    return registry.create_question(session_id=session_id, cwd="/work", questions=QUESTIONS)


def test_create_question_sets_deadline_and_lease() -> None:
    registry, clock, _ = _registry(timeout_s=600)
    ask = _question(registry)
    assert (ask.kind, ask.state, ask.session_id, ask.cwd) == ("question", "open", "s1", "/work")
    assert ask.questions == QUESTIONS
    assert ask.deadline == clock.now + 600
    assert ask.lease_until == clock.now + 60
    assert registry.get(ask.id) is ask
    assert registry.open_asks() == [ask]


def test_create_reply_uses_fixed_deadline() -> None:
    registry, clock, _ = _registry(timeout_s=600)
    ask = registry.create_reply(session_id="s1", cwd="/work", message="Continue?")
    assert (ask.kind, ask.message) == ("reply", "Continue?")
    assert ask.deadline == clock.now + 3540
    assert ask.lease_until == clock.now + 60


def test_new_reply_closes_the_old_reply_of_the_same_session() -> None:
    registry, _, _ = _registry()
    first = registry.create_reply(session_id="s1", cwd="/w", message="one")
    other = registry.create_reply(session_id="s2", cwd="/w", message="other")
    second = registry.create_reply(session_id="s1", cwd="/w", message="two")
    assert first.state == "closed"
    assert second.state == "open"
    assert other.state == "open"
    assert registry.open_asks() == [other, second]


def test_answer_accepts_labels_joined_labels_and_free_text() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    done = registry.answer(ask.id, {"Which color?": "Red", "Which sizes?": "S, L"}, "dashboard")
    assert done.state == "answered"
    assert done.source == "dashboard"
    assert done.answers == {"Which color?": "Red", "Which sizes?": "S, L"}
    other = _question(registry)
    free = registry.answer(other.id, {"Which color?": "Green", "Which sizes?": "XXL, M"}, "telegram")
    assert free.answers == {"Which color?": "Green", "Which sizes?": "XXL, M"}
    assert free.source == "telegram"


@pytest.mark.parametrize(
    "answers",
    [
        {"Which color?": "Red"},
        {"Which color?": "Red", "Which sizes?": ""},
        {"Which color?": "   ", "Which sizes?": "S"},
        {"Which color?": "Red", "Which sizes?": "S", "Extra?": "x"},
        {"Which color?": "Red", "Unknown?": "S"},
        {"Which color?": "Red", "Which sizes?": "x" * 8193},
    ],
    ids=["missing", "empty", "blank", "unknown-extra", "unknown-key", "too-long"],
)
def test_answer_rejects_invalid_sets_and_stays_open(answers: dict[str, str]) -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    with pytest.raises(SessionAskInvalid):
        registry.answer(ask.id, answers, "dashboard")
    assert ask.state == "open"


def test_answer_accepts_free_text_of_8192_characters() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    done = registry.answer(ask.id, {"Which color?": "x" * 8192, "Which sizes?": "M"}, "dashboard")
    assert done.state == "answered"


def test_first_answer_wins_and_later_calls_raise() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    registry.answer(ask.id, {"Which color?": "Red", "Which sizes?": "S"}, "telegram")
    with pytest.raises(SessionAskClosed):
        registry.answer(ask.id, {"Which color?": "Blue", "Which sizes?": "M"}, "dashboard")
    assert ask.answers["Which color?"] == "Red"
    assert ask.source == "telegram"


def test_first_send_reply_wins_and_later_calls_raise() -> None:
    registry, _, _ = _registry()
    ask = registry.create_reply(session_id="s1", cwd="/w", message="ok?")
    done = registry.send_reply(ask.id, "yes", "dashboard")
    assert (done.state, done.reply, done.source) == ("answered", "yes", "dashboard")
    with pytest.raises(SessionAskClosed):
        registry.send_reply(ask.id, "no", "telegram")
    with pytest.raises(SessionAskClosed):
        registry.answer(ask.id, {}, "telegram")


def test_send_reply_rejects_empty_and_too_long_text() -> None:
    registry, _, _ = _registry()
    ask = registry.create_reply(session_id="s1", cwd="/w", message="ok?")
    with pytest.raises(SessionAskInvalid):
        registry.send_reply(ask.id, "  ", "dashboard")
    with pytest.raises(SessionAskInvalid):
        registry.send_reply(ask.id, "x" * 8193, "dashboard")
    assert ask.state == "open"


def test_send_reply_on_a_question_is_invalid() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    with pytest.raises(SessionAskInvalid):
        registry.send_reply(ask.id, "hi", "dashboard")


def test_close_session_closes_only_that_sessions_open_asks() -> None:
    registry, _, _ = _registry()
    mine = _question(registry, "s1")
    reply = registry.create_reply(session_id="s1", cwd="/w", message="m")
    theirs = _question(registry, "s2")
    answered = _question(registry, "s1")
    registry.answer(answered.id, {"Which color?": "Red", "Which sizes?": "S"}, "dashboard")
    closed = registry.close_session("s1")
    assert closed == [mine, reply]
    assert (mine.state, reply.state, theirs.state, answered.state) == ("closed", "closed", "open", "answered")


def test_deadline_expiry_marks_the_ask_expired() -> None:
    registry, clock, _ = _registry(timeout_s=600)
    ask = _question(registry)
    for _ in range(10):
        clock.now += 59
        ask.lease_until = clock.now + 60
        assert registry.sweep()[0] == []
    clock.now = ask.created_at + 600
    ask.lease_until = clock.now + 60
    expired, _ = registry.sweep()
    assert expired == [ask]
    assert ask.state == "expired"
    assert registry.open_asks() == []


def test_lease_expiry_closes_the_ask() -> None:
    registry, clock, _ = _registry()
    ask = _question(registry)
    clock.now += 59
    assert registry.sweep()[0] == []
    clock.now += 1
    closed, _ = registry.sweep()
    assert closed == [ask]
    assert ask.state == "closed"


@pytest.mark.asyncio
async def test_wait_renews_the_lease() -> None:
    registry, clock, _ = _registry()
    ask = _question(registry)
    clock.now += 50
    result = await registry.wait(ask.id, 0.01)
    assert result is ask
    assert ask.state == "open"
    assert ask.lease_until == clock.now + 60
    clock.now += 59
    assert registry.sweep()[0] == []


@pytest.mark.asyncio
async def test_wait_returns_when_an_answer_arrives() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    waiter = asyncio.create_task(registry.wait(ask.id, 5))
    await asyncio.sleep(0.01)
    assert not waiter.done()
    registry.answer(ask.id, {"Which color?": "Blue", "Which sizes?": "M"}, "telegram")
    result = await asyncio.wait_for(waiter, 1)
    assert result.state == "answered"


@pytest.mark.asyncio
async def test_wait_returns_when_the_session_closes() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    waiter = asyncio.create_task(registry.wait(ask.id, 5))
    await asyncio.sleep(0.01)
    registry.close_session("s1")
    assert (await asyncio.wait_for(waiter, 1)).state == "closed"


@pytest.mark.asyncio
async def test_wait_does_not_block_other_registry_calls() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    waiter = asyncio.create_task(registry.wait(ask.id, 5))
    await asyncio.sleep(0.01)
    assert registry.open_asks() == [ask]
    registry.close_session("s1")
    await waiter


def test_tool_question_is_due_for_notification_at_once_one_time() -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    assert registry.sweep() == ([], [ask])
    assert ask.notified
    assert registry.sweep() == ([], [])


def test_reply_request_is_due_after_120_seconds_one_time() -> None:
    registry, clock, _ = _registry()
    ask = registry.create_reply(session_id="s1", cwd="/w", message="m")
    clock.now += 119
    ask.lease_until = clock.now + 60
    assert registry.sweep() == ([], [])
    clock.now += 1
    ask.lease_until = clock.now + 60
    assert registry.sweep() == ([], [ask])
    clock.now += 5
    ask.lease_until = clock.now + 60
    assert registry.sweep() == ([], [])


def test_closed_reply_is_never_due_for_notification() -> None:
    registry, clock, _ = _registry()
    registry.create_reply(session_id="s1", cwd="/w", message="m")
    registry.close_session("s1")
    clock.now += 200
    assert registry.sweep() == ([], [])


def test_reply_deadline_is_3540_seconds() -> None:
    registry, clock, _ = _registry(timeout_s=30)
    ask = registry.create_reply(session_id="s1", cwd="/w", message="m")
    clock.now += 3539
    ask.lease_until = clock.now + 60
    assert registry.sweep()[0] == []
    clock.now += 1
    ask.lease_until = clock.now + 60
    assert registry.sweep()[0] == [ask]
    assert ask.state == "expired"


def test_listener_runs_after_create_and_each_state_change() -> None:
    registry, _, _ = _registry()
    seen: list[tuple[str, str]] = []
    registry.add_listener(lambda ask: seen.append((ask.id, ask.state)))
    ask = _question(registry)
    registry.answer(ask.id, {"Which color?": "Red", "Which sizes?": "S"}, "dashboard")
    reply = registry.create_reply(session_id="s1", cwd="/w", message="m")
    registry.close_session("s1")
    assert seen == [(ask.id, "open"), (ask.id, "answered"), (reply.id, "open"), (reply.id, "closed")]


@pytest.mark.asyncio
async def test_hub_publishes_session_question_on_create_and_state_change() -> None:
    registry, _, hub = _registry()
    with hub.subscribe() as sub:
        ask = _question(registry)
        assert await sub.wait(1)
        assert sub.drain() == [("", "session_question")]
        sub.clear()
        registry.answer(ask.id, {"Which color?": "Red", "Which sizes?": "S"}, "dashboard")
        assert await sub.wait(1)
        assert sub.drain() == [("", "session_question")]


@pytest.mark.asyncio
async def test_runtime_sweep_closes_a_lapsed_ask_and_stops_on_close(tmp_path, monkeypatch) -> None:
    from refract.config import DaemonConfig
    from refract.runtime import Runtime

    monkeypatch.setattr("refract.runtime.SESSION_ASK_SWEEP_INTERVAL_S", 0.02)
    runtime = Runtime(DaemonConfig(home=tmp_path, session_ask_timeout_s=30))
    clock = Clock()
    runtime.session_asks._clock = clock
    await runtime.start()
    try:
        ask = _question(runtime.session_asks)
        with runtime.hub.subscribe() as sub:
            clock.now += 61
            assert await sub.wait(2)
            assert ("", "session_question") in sub.drain()
        # The 30 s config deadline passes before the 60 s lease, so this also shows the config wiring.
        assert ask.state == "expired"
        assert runtime.session_asks_task is not None
    finally:
        await runtime.close()
    assert runtime.session_asks_task is None


@pytest.mark.asyncio
@pytest.mark.parametrize("wait_s", [30, 120])
async def test_active_wait_keeps_the_lease_while_the_wait_runs(wait_s: int) -> None:
    registry, clock, _ = _registry(timeout_s=600)
    ask = _question(registry)
    waiter = asyncio.create_task(registry.wait(ask.id, 5))
    await asyncio.sleep(0.01)
    clock.now += wait_s
    assert registry.sweep()[0] == []
    assert ask.state == "open"
    registry.close_session("s1")
    await waiter


@pytest.mark.asyncio
async def test_lease_runs_from_the_end_of_the_wait() -> None:
    registry, clock, _ = _registry(timeout_s=600)
    ask = _question(registry)
    waiter = asyncio.create_task(registry.wait(ask.id, 0.05))
    await asyncio.sleep(0.01)
    clock.now += 100
    await waiter
    assert ask.lease_until == clock.now + 60
    clock.now += 61
    assert registry.sweep()[0] == [ask]


def test_create_reply_closes_the_old_reply_and_adds_the_new_one_in_one_lock_section() -> None:
    registry, _, _ = _registry()
    first = registry.create_reply(session_id="s1", cwd="/w", message="one")
    seen: list[list[str]] = []

    class Probe:
        """Wraps the registry lock and records the open reply ids at each release."""

        def __init__(self, inner) -> None:
            self.inner = inner

        def __enter__(self):
            return self.inner.__enter__()

        def __exit__(self, *args):
            seen.append(sorted(ask.id for ask in registry._asks.values() if ask.state == "open"))
            return self.inner.__exit__(*args)

    registry._lock = Probe(registry._lock)  # type: ignore[assignment]
    second = registry.create_reply(session_id="s1", cwd="/w", message="two")

    assert first.state == "closed" and second.state == "open"
    # The first lock release after the call starts already shows the old ask closed and the new one open.
    assert seen[0] == [second.id]


def test_create_reply_racing_threads_leave_one_open_reply() -> None:
    registry, _, _ = _registry()
    import threading

    barrier = threading.Barrier(8)

    def create(index: int) -> None:
        barrier.wait()
        registry.create_reply(session_id="s1", cwd="/w", message=str(index))

    threads = [threading.Thread(target=create, args=(i,)) for i in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert len(registry.open_asks()) == 1


@pytest.mark.asyncio
async def test_emit_iterates_a_copy_of_the_waiter_list(monkeypatch) -> None:
    registry, _, _ = _registry()
    ask = _question(registry)
    first = asyncio.create_task(registry.wait(ask.id, 5))
    second = asyncio.create_task(registry.wait(ask.id, 5))
    await asyncio.sleep(0.01)
    woken: list[asyncio.Event] = []

    def fake_call_soon(loop, callback) -> None:
        # A waiter that leaves while `_emit` runs must not make `_emit` skip the next waiter.
        registry._waiters[ask.id].clear()
        woken.append(callback.__self__)
        callback()

    monkeypatch.setattr("refract.scheduling.session_asks.call_soon_safely", fake_call_soon)
    registry.close_session("s1")
    await asyncio.wait_for(asyncio.gather(first, second), 1)
    assert len(woken) == 2


@pytest.mark.asyncio
async def test_reply_created_after_a_close_with_a_different_prompt_id_is_closed_at_once() -> None:
    registry, clock, hub = _registry()
    registry.close_session("s1", "p2")
    with hub.subscribe() as sub:
        ask = registry.create_reply(session_id="s1", cwd="/w", message="late", prompt_id="p1")
        assert await sub.wait(1)
        assert sub.drain() == [("", "session_question")]
    assert ask.state == "closed"
    assert registry.open_asks() == []
    clock.now += 200
    assert registry.sweep() == ([], [])
    assert (await asyncio.wait_for(registry.wait(ask.id, 5), 1)).state == "closed"


def test_reply_created_after_a_close_with_the_same_prompt_id_stays_open() -> None:
    registry, _, _ = _registry()
    registry.close_session("s1", "p2")
    ask = registry.create_reply(session_id="s1", cwd="/w", message="now", prompt_id="p2")
    assert ask.state == "open"
    assert registry.open_asks() == [ask]


def test_reply_without_a_prompt_id_or_without_a_recorded_input_stays_open() -> None:
    registry, _, _ = _registry()
    assert registry.create_reply(session_id="s1", cwd="/w", message="a", prompt_id="p1").state == "open"
    registry.close_session("s2", "p9")
    assert registry.create_reply(session_id="s2", cwd="/w", message="b").state == "open"
    assert registry.create_reply(session_id="s3", cwd="/w", message="c", prompt_id="p1").state == "open"


def test_close_without_a_prompt_id_keeps_the_recorded_prompt_id() -> None:
    registry, _, _ = _registry()
    registry.close_session("s1", "p2")
    registry.close_session("s1")
    assert registry.create_reply(session_id="s1", cwd="/w", message="x", prompt_id="p1").state == "closed"


@pytest.mark.asyncio
async def test_latest_input_prompt_id_entry_is_dropped_after_3600_seconds_without_asks() -> None:
    registry, clock, _ = _registry()
    registry.close_session("s1", "p1")
    registry.close_session("s2", "p2")
    kept = registry.create_reply(session_id="s2", cwd="/w", message="m", prompt_id="p2")
    # An active wait keeps the ask past its 60 s lease, until its 3540 s deadline.
    waiter = asyncio.create_task(registry.wait(kept.id, 5))
    await asyncio.sleep(0.01)
    clock.now += 3599
    registry.sweep()
    assert set(registry._input_prompt) == {"s1", "s2"}
    clock.now += 2
    registry.sweep()
    # s1 has no ask and its entry is older than 3600 s. s2 still has an ask in the registry.
    assert kept.state == "expired" and registry.get(kept.id) is kept
    assert set(registry._input_prompt) == {"s2"}
    await waiter
    clock.now += 400
    registry.sweep()
    assert registry.get(kept.id) is None
    registry.sweep()
    assert registry._input_prompt == {}
