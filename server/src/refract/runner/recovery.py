"""Startup recovery: interrupt jobs a previous daemon left running and kill their stale worker groups."""

from __future__ import annotations

from collections.abc import Awaitable, Callable

from refract.config.models import RemoteHostConfig
from refract.logging_setup import get_logger
from refract.remote.paths import parse_remote_path
from refract.remote.transport import RemoteError, reap
from refract.runner.processes import kill_stale_group
from refract.scheduling.hub import Hub
from refract.store.database import Database
from refract.store.pool import run_db, run_sync

log = get_logger("runtime")


async def recover_interrupted(
    database: Database, hub: Hub, notify: Callable[[str], Awaitable[None]],
    remote_host: Callable[[str], RemoteHostConfig] | None = None,
) -> int:
    """Mark `running` jobs `interrupted`, kill their worker groups, notify, and publish `terminal`.

    A remote project's last attempt is reaped on its host. Returns the number of interrupted jobs.
    `queued` jobs are left for the caller to resume.
    """
    await run_db(database.reset_orphaned_target_probes)
    interrupted = await run_db(database.interrupt_active_jobs)
    for job in interrupted:
        if remote_host is not None:
            await _reap_remote(database, remote_host, str(job["id"]), str(job["project_id"]))
        if job["pgid"]:
            killed = await run_sync(kill_stale_group, int(job["pgid"]), str(job["id"]))
            log.info("Stale worker group checked", extra={"event": "job.worker_group", "job_id": job["id"], "pgid": job["pgid"], "killed": killed})
    for job in interrupted:
        await notify(str(job["id"]))
        hub.publish(str(job["id"]), "terminal")
    return len(interrupted)


async def _reap_remote(
    database: Database, remote_host: Callable[[str], RemoteHostConfig], job_id: str, project_id: str,
) -> None:
    """Kill the job's last remote attempt; the attempt id is `<job id>-<attempt seq>`, as the runner launched it."""
    project = await run_db(database.project, project_id)
    address = None if project is None else parse_remote_path(project.root)
    attempts = await run_db(database.job_attempts, job_id) if address else []
    if address is None or not attempts:
        return
    attempt_id = f"{job_id}-{max(int(row['seq']) for row in attempts)}"
    try:
        stopped = await reap(remote_host(address.host), attempt_id)
    except RemoteError as exc:
        stopped = False
        log.warning("Remote attempt reap failed", extra={"event": "remote.reap_failed", "job_id": job_id, "code": exc.code})
    except ValueError:
        stopped = False
        log.warning("Remote attempt reap skipped", extra={"event": "remote.reap_failed", "job_id": job_id, "code": "unknown_remote"})
    log.info("Remote attempt reaped", extra={"event": "job.remote_reap", "job_id": job_id, "attempt": attempt_id, "stopped": stopped})
