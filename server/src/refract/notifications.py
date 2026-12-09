"""Desktop notification delivery for terminal jobs and available updates."""

from __future__ import annotations

from notifypy import Notify

from refract.models import JobView


def send_job_notification(job: JobView, project_name: str) -> bool:
    """Send a desktop notification when a job completes."""
    notification = Notify()
    notification.application_name = "Refract"
    notification.title = f"Refract job {job.state}"
    target = job.target_id or "-"
    notification.message = f"{project_name} / {job.session} / {job.agent} / {target}"
    return bool(notification.send(block=True))


def send_update_notification(version: str) -> bool:
    """Send a desktop notification when a newer Refract release is available."""
    notification = Notify()
    notification.application_name = "Refract"
    notification.title = "Refract update available"
    notification.message = f"Refract {version} is available. Run: refract update"
    return bool(notification.send(block=True))


__all__ = ["send_job_notification", "send_update_notification"]
