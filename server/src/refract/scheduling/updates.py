"""Periodic update check and one-time desktop notification for new Refract releases."""

from __future__ import annotations

import asyncio
import threading
from collections.abc import Callable
from pathlib import Path

from refract import notifications, updater
from refract.logging_setup import get_logger

log = get_logger("runtime")
UPDATE_INITIAL_DELAY_S = 15.0
UPDATE_POLL_INTERVAL_S = 3600.0


class UpdateNotifier:
    """Periodically checks for a newer Refract release and sends a one-time desktop notice."""

    def __init__(
        self,
        home: Path,
        notifications_enabled: Callable[[], bool],
        *,
        initial_delay_s: float = UPDATE_INITIAL_DELAY_S,
        interval_s: float = UPDATE_POLL_INTERVAL_S,
    ) -> None:
        self.home = home
        self._notifications_enabled = notifications_enabled
        self._initial_delay_s = initial_delay_s
        self._interval_s = interval_s
        self.task: asyncio.Task[None] | None = None

    def start(self) -> None:
        if self.task is not None and not self.task.done():
            return
        self.task = asyncio.create_task(self._run(), name="refract-update-check")

    async def stop(self) -> None:
        task = self.task
        self.task = None
        if task is not None:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    def _check_once(self) -> None:
        if updater.update_check_disabled():
            return
        updater.run_check(home=self.home)
        version = updater.read_update_status(self.home)
        if version is None or not self._notifications_enabled():
            return
        if not updater.claim_update_notification(self.home, version):
            return
        try:
            if not notifications.send_update_notification(version):
                log.warning(
                    "Update desktop notification failed",
                    extra={"event": "update.desktop_notification_failed", "version": version},
                )
        except Exception:
            log.warning(
                "Update desktop notification failed",
                extra={"event": "update.desktop_notification_failed", "version": version},
                exc_info=True,
            )

    async def _run_check_once(self) -> None:
        loop = asyncio.get_running_loop()
        done: asyncio.Future[BaseException | None] = loop.create_future()

        def _resolve(exc: BaseException | None) -> None:
            if not done.done():
                done.set_result(exc)

        def _worker() -> None:
            exc: BaseException | None = None
            try:
                self._check_once()
            except BaseException as err:  # noqa: BLE001 - forward to awaiting coroutine
                exc = err
            try:
                loop.call_soon_threadsafe(_resolve, exc)
            except RuntimeError:
                # Loop already closed after stop() abandoned this daemon thread.
                return

        thread = threading.Thread(
            target=_worker,
            daemon=True,
            name="refract-update-check",
        )
        thread.start()
        exc = await done
        if exc is not None:
            raise exc

    async def _run(self) -> None:
        await asyncio.sleep(self._initial_delay_s)
        while True:
            try:
                await self._run_check_once()
            except asyncio.CancelledError:
                raise
            except Exception:
                log.warning(
                    "Update check failed",
                    exc_info=True,
                    extra={"event": "update.check_failed"},
                )
            await asyncio.sleep(self._interval_s)
