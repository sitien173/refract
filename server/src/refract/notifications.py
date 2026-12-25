"""Desktop notification delivery for terminal jobs, session asks, and available updates."""

from __future__ import annotations

import os

from notifypy import Notify

from refract.models import JobView


def _enabled() -> bool:
    """Return False when ``REFRACT_DESKTOP_NOTIFICATIONS=0``, otherwise True."""
    return os.environ.get("REFRACT_DESKTOP_NOTIFICATIONS", "").strip() != "0"


def send_job_notification(job: JobView, project_name: str) -> bool:
    """Send a desktop notification when a job completes."""
    if not _enabled():
        return True
    notification = Notify()
    notification.application_name = "Refract"
    notification.title = f"Refract job {job.state}"
    target = job.target_id or "-"
    notification.message = f"{project_name} / {job.session} / {job.agent} / {target}"
    return bool(notification.send(block=True))


def send_update_notification(version: str) -> bool:
    """Send a desktop notification when a newer Refract release is available."""
    if not _enabled():
        return True
    notification = Notify()
    notification.application_name = "Refract"
    notification.title = "Refract update available"
    notification.message = f"Refract {version} is available. Run: refract update"
    return bool(notification.send(block=True))


def send_session_ask_notification(kind: str, project_name: str) -> bool:
    """Send a desktop notification for a session ask. The message holds the project folder, never the text."""
    if not _enabled():
        return True
    notification = Notify()
    notification.application_name = "Refract"
    notification.title = "Refract question" if kind == "question" else "Refract session waiting"
    notification.message = project_name
    return bool(notification.send(block=True))


__all__ = ["send_job_notification", "send_session_ask_notification", "send_update_notification"]
