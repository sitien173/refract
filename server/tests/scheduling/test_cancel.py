from __future__ import annotations

import asyncio
import threading

import pytest

from refract.models import OrchestrationError
from refract.scheduling.cancel import CancelEvent
from tests.test_runtime_v3 import _runtime


@pytest.mark.asyncio
async def test_wait_async_returns_when_already_set() -> None:
    event = CancelEvent()
    event.set()
    await asyncio.wait_for(event.wait_async(), 1)


@pytest.mark.asyncio
async def test_wait_async_wakes_on_set_from_another_thread() -> None:
    event = CancelEvent()
    waiter = asyncio.create_task(event.wait_async())
    await asyncio.sleep(0)
    assert not waiter.done()
    threading.Thread(target=event.set).start()
    await asyncio.wait_for(waiter, 2)
    assert event.is_set()


@pytest.mark.asyncio
async def test_every_waiter_wakes_and_cancelled_waiters_are_dropped() -> None:
    event = CancelEvent()
    first, second, dropped = (asyncio.create_task(event.wait_async()) for _ in range(3))
    await asyncio.sleep(0)
    dropped.cancel()
    await asyncio.gather(dropped, return_exceptions=True)
    event.set()
    await asyncio.wait_for(asyncio.gather(first, second), 1)
    assert not event._waiters


@pytest.mark.asyncio
async def test_cancel_rejects_a_running_host_job_and_leaves_its_token_valid(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        runtime.database.create_board(project.id, "s", [{"number": 1, "title": "One", "files": ["one"], "depends_on": []}])
        job = await runtime.open_host_job(project.root, "s", 1, "worker", "sonnet", "go")
        token = (runtime.config.home / "host-tokens" / job.id).read_text(encoding="utf-8").strip()
        with pytest.raises(OrchestrationError) as raised:
            await runtime.cancel_job(job.id)
        assert raised.value.code == "invalid_state"
        assert raised.value.next_action == "Stop the sub-agent in the host, then call close_host_job with state=cancelled."
        assert runtime.ask_registry.validate_token(token) == job.id
        assert runtime.database.job(job.id).state == "running"
        await runtime.close_host_job(job.id, "cancelled", "", "")
        assert await runtime.cancel_job(job.id) == "already_terminal"
    finally:
        await runtime.close()
