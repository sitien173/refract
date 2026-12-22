"""Wiring for durable direct-directory jobs: construct the parts, start and stop them, delegate to them."""

from __future__ import annotations

import asyncio
import threading
import time
import uuid
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Any

from refract.api.http.repos import repo_compare_key
from refract.config import DaemonConfig, sanitize_config_error
from refract.config.catalog import Catalog
from refract.host_tokens import purge_tokens, remove_token, write_token
from refract.logging_setup import get_logger
from refract.models import (
    LIST_JOB_ID_ACTION,
    UNKNOWN_JOB_MESSAGE,
    ActionResult,
    ConfigHealth,
    DaemonStatusResult,
    JobView,
    OrchestrationError,
    ProjectView,
    SubmissionResult,
    TargetView,
)
from refract.notifications import send_session_ask_notification
from refract.quotas import QuotaMonitor
from refract.runner.attempts import TargetExecutor
from refract.runner.drivers import DriverRegistry
from refract.runner.jobs import JobNotifier, JobRunner, _noop_notifier
from refract.runner.notify import notify_job
from refract.runner.projects import resolve_project
from refract.runner.recovery import recover_interrupted, recover_workspaces
from refract.runner.session_scope import phase_session
from refract.runner.submission import Admission
from refract.runner.workspaces import WorkspaceManager
from refract.scheduling import retention
from refract.scheduling.asks import AskRegistry, answer_job
from refract.scheduling.cancellation import Canceller, CancelStatus
from refract.scheduling.hub import Hub
from refract.scheduling.progress import ProgressBoard
from refract.scheduling.scheduler import ProjectScheduler
from refract.scheduling.session_asks import SessionAskRegistry
from refract.scheduling.updates import UpdateNotifier
from refract.scheduling.waiting import WaitResult, wait_jobs
from refract.store.boards import AuthorKind
from refract.store.database import Database
from refract.store.pool import run_db, run_on, run_sync
from refract.telegram.bot import TelegramBotClient
from refract.telegram.relay import TelegramRelay

log = get_logger("runtime")
SESSION_ASK_SWEEP_INTERVAL_S = 1.0
HOST_LEASE_SWEEP_INTERVAL_S = 1.0
HOST_CLOSE_STATES = ("succeeded", "failed", "cancelled")
# `refract serve` hands the bot token over here after it removes it from `os.environ`.
_telegram_token: str | None = None


def provide_telegram_token(token: str | None) -> None:
    """Keep the Telegram bot token in memory for the next `Runtime`."""
    global _telegram_token
    _telegram_token = token.strip() if token and token.strip() else None


class Runtime:
    def __init__(
        self, config: DaemonConfig, *, notifier: JobNotifier | None = None, telegram_token: str | None = None
    ) -> None:
        self.config = config
        self._telegram_token = telegram_token or _telegram_token
        self.config.home.mkdir(parents=True, exist_ok=True)
        self.database = Database(config.database_path)
        self.hub = Hub()
        self.progress_board = ProgressBoard()
        self._progress_timers: dict[str, asyncio.TimerHandle] = {}
        self.ask_registry = AskRegistry(self.database, self.hub)
        self.session_asks = SessionAskRegistry(self.hub, timeout_s=config.session_ask_timeout_s)
        self.session_asks_task: asyncio.Task[None] | None = None
        self.host_lease_task: asyncio.Task[None] | None = None
        self.telegram_relay: TelegramRelay | None = None
        self._session_ask_notifications: set[asyncio.Task[None]] = set()
        self._closing = False
        self._loop: asyncio.AbstractEventLoop | None = None
        self._lock = threading.RLock()
        # Projects with a checkpoint restore in progress; admission refuses their jobs.
        self._restoring: set[str] = set()
        # Jobs whose terminal transition the runner reported; `_publish_terminal` publishes only for these.
        self._terminal_jobs: set[str] = set()
        self.notifier = notifier or _noop_notifier
        self.catalogs = Catalog(config, self._lock, self._refresh_executor)
        self.quotas = QuotaMonitor(ttl_s=config.quota_poll_interval_s)
        self.target_executor = TargetExecutor(
            config, self.database, DriverRegistry(),
            ask_registry=self.ask_registry,
            environment_resolver=self.catalogs.resolve_target_environment,
            quota_reader=self.quotas.read,
        )
        self.workspaces = WorkspaceManager(
            self.database, self.database.results_dir.parent,
            lambda root: self.catalogs.for_root(root).workspace_setup,
        )
        self.runner = JobRunner(
            self.database,
            self.target_executor,
            is_closing=lambda: self._closing,
            notifier=self._notify_job,
            on_terminal=self._job_terminal,
            on_started=lambda job_id: self.hub.publish(job_id, "running"),
            workspaces=self.workspaces,
        )
        self.scheduler = ProjectScheduler(config.max_jobs, self.runner.run, self._publish_terminal)
        self.admission = Admission(
            self.database, self.catalogs, self.target_executor, self._lock, lambda: self._closing,
            lambda project_id: project_id in self._restoring,
        )
        self.canceller = Canceller(self.database, self.scheduler, self.hub, self.ask_registry, self._notify_job)
        self.retention = retention.RetentionSweep(self.database, lambda: self.prune_retained_transcripts())
        self.update_notifier = UpdateNotifier(
            self.config.home,
            lambda: self.catalogs.current.notifications.enabled,
        )
        log.debug("Runtime initialized", extra={"event": "runtime.initialized", "database": config.database_path.as_posix(), "max_jobs": config.max_jobs})

    def _refresh_executor(self, catalog: DaemonConfig) -> None:
        """Apply a reloaded catalog on the loop that owns the executor, whichever thread reloaded it."""
        self.quotas.ttl_s = catalog.quota_poll_interval_s
        try:
            running_loop = asyncio.get_running_loop()
        except RuntimeError:
            running_loop = None
        if self._loop is not None and self._loop is not running_loop:
            self._loop.call_soon_threadsafe(self.target_executor.refresh_configuration, catalog)
        else:
            self.target_executor.refresh_configuration(catalog)

    async def _notify_job(self, job_id: str) -> None:
        await notify_job(self.database, self.catalogs.current, self.notifier, job_id)

    @property
    def closing(self) -> bool:
        return self._closing

    @property
    def drivers(self) -> DriverRegistry:
        return self.target_executor.drivers

    @drivers.setter
    def drivers(self, value: DriverRegistry) -> None:
        self.target_executor.drivers = value

    @property
    def catalog(self) -> DaemonConfig:
        return self.catalogs.current

    @property
    def config_health(self) -> ConfigHealth:
        return self.catalogs.health.model_copy()

    def prune_retained_transcripts(self, days: int = retention.DEFAULT_RETENTION_DAYS) -> None:
        retention.prune(self.database, days)

    async def start(self) -> None:
        self._loop = asyncio.get_running_loop()
        self._closing = False
        await run_on(self.database.executor, self.prune_retained_transcripts)
        # Host tokens live in memory only, so no token file survives a start.
        await run_sync(purge_tokens, self.config.home)
        interrupted = await recover_interrupted(self.database, self.hub, self._notify_job)
        await recover_workspaces(self.workspaces)
        for target in self.catalog.targets:
            await self.drivers.supports_structured_streaming(target)
        await self.scheduler.start()
        self.retention.start()
        self.update_notifier.start()
        await self._start_telegram_relay()
        self.session_asks_task = asyncio.create_task(self._sweep_session_asks(), name="refract-session-ask-sweep")
        self.host_lease_task = asyncio.create_task(self._sweep_host_leases(), name="refract-host-lease-sweep")
        for job_id, _project_id in await run_db(self.database.queued_jobs):
            await self._enqueue_record(job_id)
        log.info("Scheduler started", extra={"event": "scheduler.started", "workers": self.scheduler.workers, "interrupted_jobs": interrupted, "queued_jobs": self.scheduler.queued_jobs})

    async def close(self) -> None:
        self._closing = True
        for handle in self._progress_timers.values():
            handle.cancel()
        self._progress_timers.clear()
        self.hub.wake()
        await self.retention.stop()
        await self.update_notifier.stop()
        sweep, self.session_asks_task = self.session_asks_task, None
        if sweep is not None:
            sweep.cancel()
            await asyncio.gather(sweep, return_exceptions=True)
        lease_sweep, self.host_lease_task = self.host_lease_task, None
        if lease_sweep is not None:
            lease_sweep.cancel()
            await asyncio.gather(lease_sweep, return_exceptions=True)
        relay, self.telegram_relay = self.telegram_relay, None
        if relay is not None:
            await relay.stop()
        pending = list(self._session_ask_notifications)
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
        await self.scheduler.close()
        await self.canceller.drain()
        await run_sync(self.database.close)
        log.info("Scheduler stopped", extra={"event": "scheduler.stopped"})

    async def _start_telegram_relay(self) -> None:
        """Start the bot only when both the token and `[telegram]` exist. The client alone holds the token."""
        token, self._telegram_token = self._telegram_token, None
        user_id = self.config.telegram_user_id
        if token and user_id is not None:
            self.telegram_relay = TelegramRelay(self.session_asks, TelegramBotClient(token), user_id=user_id)
            await self.telegram_relay.start()
        elif token or user_id is not None:
            missing = "[telegram] user_id" if token else "REFRACT_TELEGRAM_BOT_TOKEN"
            log.warning(
                "Telegram bot is off because %s is missing",
                missing,
                extra={"event": "telegram.relay.disabled"},
            )

    async def _sweep_session_asks(self) -> None:
        """Expire lapsed session asks once a second and send the desktop notification of each due ask.

        The registry publishes the hub signals. Each notification runs in its own task, so a slow
        notification never delays the sweep.
        """
        while True:
            await asyncio.sleep(SESSION_ASK_SWEEP_INTERVAL_S)
            try:
                _, due = self.session_asks.sweep()
            except Exception:
                log.warning("Session ask sweep failed", extra={"event": "session_ask.sweep_failed"}, exc_info=True)
                continue
            if self.telegram_relay is not None:
                for ask in due:
                    self.telegram_relay.on_due(ask)
            if not due or not self.catalogs.current.notifications.enabled:
                continue
            for ask in due:
                task = asyncio.create_task(self._notify_session_ask(ask.kind, Path(ask.cwd).name))
                self._session_ask_notifications.add(task)
                task.add_done_callback(self._session_ask_notifications.discard)

    async def _sweep_host_leases(self) -> None:
        """Expire the host jobs past their lease once a second."""
        while True:
            await asyncio.sleep(HOST_LEASE_SWEEP_INTERVAL_S)
            try:
                await self.expire_host_leases()
            except Exception:
                log.warning("Host lease sweep failed", extra={"event": "host_job.sweep_failed"}, exc_info=True)

    async def expire_host_leases(self) -> list[str]:
        """Mark each host job past its lease `interrupted` and return the IDs this call moved."""
        expired: list[str] = []
        for job_id in self.ask_registry.expired_jobs():
            if await self._finish_host(job_id, "interrupted", error="The host job lease expired."):
                expired.append(job_id)
                log.info("Host job lease expired", extra={"event": "host_job.expired", "job_id": job_id})
        return expired

    async def _notify_session_ask(self, kind: str, project_name: str) -> None:
        """Send one desktop notification. A failure is logged without the ask text."""
        try:
            if not await run_sync(send_session_ask_notification, kind, project_name):
                log.warning("Desktop notification failed", extra={"event": "session_ask.desktop_notification_failed"})
        except Exception:
            log.warning(
                "Desktop notification failed",
                extra={"event": "session_ask.desktop_notification_failed"},
                exc_info=True,
            )

    async def _enqueue_record(self, job_id: str) -> None:
        record = await run_db(self.database.job_record, job_id)
        if record is None or record["state"] != "queued":
            return
        self.scheduler.enqueue(
            job_id,
            (
                str(record["project_id"]),
                phase_session(str(record["session"]), record.get("phase")),
                str(record["agent"]),
            ),
        )
        self.hub.publish(job_id, "queued")

    async def _job_terminal(self, job_id: str, state: str, changed: bool = True) -> None:
        # The runner has committed and left its session lock; free the slot now. `terminal` is published
        # by `_publish_terminal` once the run callback returns, after the notification.
        if changed and state == "succeeded":
            record = await run_db(self.database.job_record, job_id)
            if record is not None and record["board_id"] is not None:
                self.hub.publish("", "board")
        self._terminal_jobs.add(job_id)
        self.scheduler.complete(job_id)

    def _publish_terminal(self, job_id: str) -> None:
        """Scheduler callback: publish only when the runner reported a terminal transition for this job."""
        if job_id in self._terminal_jobs:
            self._terminal_jobs.discard(job_id)
            self.hub.publish(job_id, "terminal")

    def resolve_project(self, path: str) -> ProjectView:
        return resolve_project(self.database, self.config, path)

    def publish_progress(
        self,
        root: str,
        title: str,
        steps: list[dict[str, str]],
        *,
        now: float | None = None,
    ) -> None:
        """Record the latest Coordinator progress snapshot for `root` and schedule its expiry."""
        ts = time.time() if now is None else now
        self.progress_board.publish(root, title, steps, ts)
        self._schedule_progress_expiry(root, ts)
        self.hub.publish("", "progress")

    def close_progress(self, root: str, updated_at: str) -> bool:
        """Remove the snapshot for `root` when it still has `updated_at`, and signal the dashboard."""
        if not self.progress_board.remove_if_matching(root, updated_at):
            return False
        timer = self._progress_timers.pop(repo_compare_key(root), None)
        if timer is not None:
            timer.cancel()
        self.hub.publish("", "progress")
        return True

    def _active_loop(self) -> asyncio.AbstractEventLoop | None:
        if self._loop is not None and not self._loop.is_closed():
            return self._loop
        try:
            running = asyncio.get_running_loop()
        except RuntimeError:
            return None
        return None if running.is_closed() else running

    def _schedule_progress_expiry(self, root: str, now: float) -> None:
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:
            return
        if loop.is_closed():
            return
        self._schedule_progress_expiry_on_loop(loop, root, now)

    def _schedule_progress_expiry_on_loop(
        self, loop: asyncio.AbstractEventLoop, root: str, now: float
    ) -> None:
        key = repo_compare_key(root)
        previous = self._progress_timers.pop(key, None)
        if previous is not None:
            previous.cancel()
        if self._closing or loop.is_closed():
            return
        target = self.progress_board.expiry_target(root)
        if target is None:
            return
        version, deadline = target
        delay = max(0.0, deadline - now)
        self._progress_timers[key] = loop.call_later(
            delay, self._on_progress_expiry, root, key, version
        )

    def _on_progress_expiry(self, root: str, key: str, expected_version: int) -> None:
        self._progress_timers.pop(key, None)
        if self._closing:
            return
        expired, remaining = self.progress_board.expire_if_matching(root, expected_version)
        # A snapshot read can prune the entry before this timer fires, so signal in that case too.
        if expired or remaining <= 0.0:
            self.hub.publish("", "progress")
            return
        if remaining > 0.0:
            loop = self._active_loop()
            if loop is not None:
                self._progress_timers[key] = loop.call_later(
                    remaining, self._on_progress_expiry, root, key, expected_version
                )

    async def submit(
        self,
        project_id: str,
        agent_name: str,
        prompt: str,
        *,
        session: str = "",
        profile: str = "",
        fresh: bool = False,
        review_of: Sequence[str] = (),
        reasoning: str = "",
        phase: int | None = None,
    ) -> SubmissionResult:
        job_id = str(uuid.uuid4())
        try:
            project, agent, selected_profile = await run_on(
                self.database.executor, self.admission.prepare, job_id, project_id, agent_name, prompt,
                session=session, profile=profile, fresh=fresh, review_of=review_of, reasoning=reasoning,
                phase=phase,
            )
        finally:
            # A cancelled request must not leave a committed job undispatched.
            await self._enqueue_record(job_id)
        await self._notify_job(job_id)
        log.info("Job queued", extra={"event": "job.queued", "project_id": project.id, "job_id": job_id, "agent": agent, "profile": selected_profile})
        return SubmissionResult(job_id=job_id, state="queued")

    def restore_checkpoint[R](self, project_id: str, restore: Callable[[], R]) -> R:
        """Run `restore` while the project has no queued or running checkout job; admission refuses the project until it ends.

        A job that runs in a workspace does not read or write the checkout, so it does not block the restore.
        """
        with self._lock:
            if self.database.checkout_job_active(project_id) or project_id in self._restoring:
                raise OrchestrationError(
                    "A checkout job of this project is queued or running, or another restore is running.",
                    code="invalid_state",
                    next_action="Wait for the project jobs to finish or cancel them, then restore again.",
                )
            self._restoring.add(project_id)
        try:
            return restore()
        finally:
            with self._lock:
                self._restoring.discard(project_id)

    async def submit_from_job(
        self, from_job: str, *, project_id: str = "", target: str = "", fresh: bool | None = None,
        reasoning: str | None = None,
    ) -> SubmissionResult:
        """Queue a new job that copies a terminal job; only `target`, `fresh`, and `reasoning` may differ from the source."""
        new_id = str(uuid.uuid4())
        try:
            await run_on(
                self.database.executor, self.admission.prepare_from_job,
                new_id, from_job, project_id, target, fresh, reasoning,
            )
        finally:
            await self._enqueue_record(new_id)
        await self._notify_job(new_id)
        return SubmissionResult(job_id=new_id, state="queued")

    def live_routing(self, job: JobView) -> dict[str, object]:
        kind = job.result.failure_kind
        if job.state == "succeeded":
            return {"failure_kind": kind, "retry": {"next_target": None}}
        return {"failure_kind": kind, "retry": {"next_target": self._next_target(job)}}

    @staticmethod
    def _next_target(job: JobView) -> str | None:
        """The next target the runner chose when the job finished; it never changes afterwards."""
        return job.result.next_target

    async def wait(self, job_id: str, timeout_s: int = 0) -> JobView:
        return (await self.wait_jobs([job_id], timeout_s)).job

    async def wait_jobs(self, job_ids: Sequence[str], timeout_s: float = 0) -> WaitResult:
        return await wait_jobs(self.database, self.hub, lambda: self._closing, job_ids, timeout_s)

    async def job_answer(
        self, job_id: str, answer: str, expected_question_id: str | None = None, author_kind: AuthorKind = "coordinator",
    ) -> ActionResult:
        return await answer_job(self.database, self.ask_registry, job_id, answer, expected_question_id, author_kind)

    async def cancel_job(self, job_id: str) -> CancelStatus:
        return await self.canceller.cancel_job(job_id)

    async def cancel(self, job_id: str) -> ActionResult:
        status = await self.cancel_job(job_id)
        job = await run_db(self.database.job, job_id)
        state = job.state if job is not None else "cancelled"
        if status == "already_terminal":
            return ActionResult(success=False, job_id=job_id, state=state, error=f"Job cannot be cancelled from {state}")
        return ActionResult(success=True, job_id=job_id, state=state)

    async def open_host_job(
        self, path: str, session: str, phase: int, agent: str, model: str, prompt: str
    ) -> JobView:
        """Open a running host job for a sub-agent and write its token file; no response or log holds the token."""
        project = await run_sync(self.resolve_project, path)
        job_id = str(uuid.uuid4())
        attempt_id = await run_on(
            self.database.executor, self.admission.open_host, job_id, project.id, session, phase, agent, model, prompt,
        )
        token = self.ask_registry.issue_token(job_id, attempt_id=attempt_id, lease_s=self.catalog.host_job_lease_s)
        try:
            await run_sync(write_token, self.config.home, job_id, token)
        except Exception as exc:
            await self._finish_host(job_id, "failed", error="The host token file could not be written.")
            raise OrchestrationError("The host token file could not be written.", code="internal_error") from exc
        self.hub.publish(job_id, "running")
        job = await run_db(self.database.job, job_id)
        if job is None:
            raise OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=LIST_JOB_ID_ACTION)
        log.info("Host job opened", extra={"event": "host_job.opened", "project_id": project.id, "job_id": job_id, "agent": agent})
        return job

    async def close_host_job(self, job_id: str, state: str, result: str, error: str) -> JobView:
        """Move a running host job to `state`, revoke its token, and delete its token file."""
        if state not in HOST_CLOSE_STATES:
            raise OrchestrationError(
                f"Invalid state {state!r} for a host job.",
                code="invalid_request",
                next_action="Pass state succeeded, failed, or cancelled.",
            )
        record = await run_db(self.database.job_record, job_id)
        if record is None:
            raise OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=LIST_JOB_ID_ACTION)
        if record["owner"] != "host":
            raise OrchestrationError(
                f"Job {job_id} is not a host job.",
                code="invalid_request",
                next_action="Use cancel for a queued or running external job.",
            )
        if not await self._finish_host(job_id, state, result, error):
            raise OrchestrationError(
                f"Job {job_id} is in state '{await self._state_of(job_id)}'.",
                code="invalid_state",
                next_action="Use the reply that you hold; the job is already closed.",
            )
        job = await run_db(self.database.job, job_id)
        if job is None:
            raise OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=LIST_JOB_ID_ACTION)
        return job

    async def _state_of(self, job_id: str) -> str:
        job = await run_db(self.database.job, job_id)
        return "unknown" if job is None else job.state

    async def _finish_host(self, job_id: str, state: str, result: str = "", error: str = "") -> bool:
        """Revoke the token, apply the one compare-and-set, delete the token file, and publish `terminal` on a win."""
        self.ask_registry.revoke_token(job_id)
        changed = await run_db(self.database.finish_host_job, job_id, state, text=result, error=error)
        await run_sync(remove_token, self.config.home, job_id)
        if changed:
            self.hub.publish(job_id, "terminal")
            if state == "succeeded":
                self.hub.publish("", "board")
        return changed

    def status(self) -> DaemonStatusResult:
        return DaemonStatusResult(status="stopping" if self._closing else "running", workers=self.scheduler.workers, active_jobs=self.scheduler.active_jobs, queued_jobs=self.scheduler.queued_jobs)

    def shutdown_if_idle(self, *, force: bool = False) -> dict[str, Any]:
        """Close admission and report ``stopping`` only when no job is queued or running, or when ``force`` is set."""
        with self._lock:
            counts = self.database.active_job_counts()
            running = max(counts["running"], self.scheduler.active_jobs)
            queued = max(counts["queued"], self.scheduler.queued_jobs)
            if (running or queued) and not force:
                return {"stopping": False, "running": running, "queued": queued}
            self._closing = True
            self.hub.wake()
            return {"stopping": True, "running": running, "queued": queued}

    def publish_configuration(self) -> None:
        """Reload and publish the global runtime catalog from disk after a global mutation."""
        self.catalogs.publish()

    def catalog_for_project(self, project_id: str) -> DaemonConfig:
        return self._project_catalog(project_id, self.catalogs.for_root)

    def _project_catalog(self, project_id: str, load: Any) -> DaemonConfig:
        project = self.database.project(project_id)
        if project is None:
            raise OrchestrationError(f"Unknown project: {project_id}")
        try:
            return load(Path(project.root))
        except ValueError as exc:
            raise OrchestrationError(sanitize_config_error(exc)) from exc

    def targets(self) -> list[TargetView]:
        views = self.target_executor.views(self.catalog.targets)
        target_by_id = {target.id: target for target in self.catalog.targets}
        return [
            view.model_copy(update={"backend": target_by_id[view.id].backend})
            for view in views
        ]


__all__ = ["OrchestrationError", "Runtime"]
