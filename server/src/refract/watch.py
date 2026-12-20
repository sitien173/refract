"""Monitor job events for the current project."""

from __future__ import annotations

import http.client
import ipaddress
import json
import os
import re
import signal
import sys
import time
from contextlib import closing
from pathlib import Path
from urllib.parse import quote

from refract.daemon_control import read_daemon_file
from refract.models import OrchestrationError
from refract.runner.projects import project_root

_TERMINAL = {"succeeded", "failed", "cancelled", "interrupted"}
_SAFE = re.compile(r"[A-Za-z0-9_.-]+\Z")
_AUTHOR = re.compile(r"[A-Za-z0-9_.:-]+\Z")


def _line(job_id: str, job: dict, project: Path, seen: set[tuple[str, str]]) -> str | None:
    agent, state, root = job.get("agent"), job.get("state"), job.get("project_root")
    if not isinstance(state, str) or not all(
        isinstance(value, str) and _SAFE.fullmatch(value) for value in (job_id, agent, state)
    ):
        return None
    if not isinstance(root, str) or not root:
        return None
    if os.path.normcase(str(Path(root).resolve())) != os.path.normcase(str(project.resolve())):
        return None
    if state not in _TERMINAL and not job.get("pending_question"):
        return None
    question = job.get("pending_question")
    question_id = question.get("question_id") if isinstance(question, dict) else None
    # A pending question has its own key, so each question of a running job reports once.
    key = (job_id, f"question:{question_id}") if state not in _TERMINAL and question_id is not None else (job_id, state)
    if key in seen:
        return None
    seen.add(key)
    return f'refract job {job_id} {agent} {state}: call wait(job_ids=["{job_id}"], timeout_s=0)'


def _mention_line(post: object) -> str | None:
    if not isinstance(post, dict):
        return None
    slug, post_id, phase, author, head = (post.get(key) for key in ("board", "id", "phase", "author", "head"))
    if not isinstance(slug, str) or not _SAFE.fullmatch(slug) or not isinstance(author, str) or not _AUTHOR.fullmatch(author):
        return None
    if type(post_id) is not int or not (phase is None or type(phase) is int) or not isinstance(head, str):
        return None
    text = "".join(ch for ch in head if ch.isprintable())[:120]
    return f"board {slug} post {post_id} phase {'-' if phase is None else phase} from {author} mentions coordinator: {text}"


def _mentions(host: str, port: int, headers: dict[str, str], project: Path, after: int | None) -> tuple[list[str], int | None]:
    """Mention lines for posts above after, and the new cursor; with after None, only the newest post ID."""
    query = f"root={quote(str(project), safe='')}&target=role%3Acoordinator"
    if after is not None:
        query += f"&after={after}"
    with closing(http.client.HTTPConnection(host.strip("[]"), port, timeout=20)) as stream:
        stream.request("GET", f"/dashboard/api/mentions?{query}", headers=headers)
        reply = stream.getresponse()
        if reply.status != 200:
            return [], after
        try:
            data = json.loads(reply.read())
        except ValueError:
            return [], after
    if not isinstance(data, dict):
        return [], after
    if after is None:
        newest = data.get("newest")
        return [], newest if type(newest) is int else None
    posts = data.get("posts")
    lines: list[str] = []
    for post in posts if isinstance(posts, list) else []:
        line = _mention_line(post)
        if line is not None:
            lines.append(line)
            after = max(after, post["id"])
    return lines, after


def _print(lines: list[str]) -> None:
    for line in lines:
        sys.stdout.write(line + "\n")
    sys.stdout.flush()


def _loopback(host: str) -> bool:
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host.strip("[]")).is_loopback
    except ValueError:
        return False


class _Stopped(Exception):
    pass


def _stop(signum: int, frame: object) -> None:
    raise _Stopped


def watch(path: str | None = None) -> int:
    if os.environ.get("REFRACT_DISABLE") or os.environ.get("REFRACT_JOB_ID"):
        return 0
    try:
        project = project_root(path or os.getcwd())
    except (OrchestrationError, OSError):
        return 0
    previous = signal.signal(signal.SIGTERM, _stop)
    seen: set[tuple[str, str]] = set()
    cursor: int | None = None
    delay = 0.5
    try:
        while True:
            try:
                daemon = read_daemon_file()
                if daemon is not None:
                    token, host, port, _ = daemon
                    if _loopback(host):
                        headers = {"Authorization": f"Bearer {token}"}
                        with closing(http.client.HTTPConnection(host.strip("[]"), port, timeout=20)) as stream:
                            stream.request("GET", "/dashboard/api/events", headers=headers)
                            response = stream.getresponse()
                            if response.status == 200:
                                delay = 0.5
                                first = cursor is None
                                lines, cursor = _mentions(host, port, headers, project, cursor)
                                if not first:
                                    _print(lines)
                                for raw in response:
                                    if not raw.startswith(b"data:"):
                                        continue
                                    try:
                                        event = json.loads(raw[5:])
                                        if isinstance(event, dict) and event.get("kind") == "board":
                                            lines, cursor = _mentions(host, port, headers, project, cursor)
                                            _print(lines)
                                            continue
                                        job_id = event.get("job_id") if isinstance(event, dict) else None
                                        if not isinstance(job_id, str) or not _SAFE.fullmatch(job_id):
                                            continue
                                        with closing(http.client.HTTPConnection(host.strip("[]"), port, timeout=20)) as detail:
                                            detail.request("GET", f"/dashboard/api/jobs/{quote(job_id, safe='')}", headers=headers)
                                            reply = detail.getresponse()
                                            if reply.status != 200:
                                                continue
                                            job = json.loads(reply.read())
                                        if isinstance(job, dict):
                                            line = _line(job_id, job, project, seen)
                                            if line:
                                                sys.stdout.write(line + "\n")
                                                sys.stdout.flush()
                                    except (ValueError, OSError, http.client.HTTPException):
                                        continue
            except (http.client.HTTPException, OSError):
                pass
            time.sleep(delay)
            delay = min(delay * 2, 10.0)
    except (_Stopped, KeyboardInterrupt):
        return 0
    finally:
        signal.signal(signal.SIGTERM, previous)
