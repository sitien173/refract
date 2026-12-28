"""Seed a Refract home with fixed rows and start the server under test on it, for the Playwright e2e run.

The seed writes the database with sqlite3 and the frozen schema 12 DDL of `schema12.sql`, so it needs no refract
module. REFRACT_BIN selects the server that serves the seeded home; see `tests/harness.py`.
"""

from __future__ import annotations

import atexit
import hashlib
import json
import os
import signal
import sqlite3
import subprocess
import tempfile
import time
import uuid
from datetime import UTC, datetime, timedelta
from pathlib import Path

from tests.harness import NO_NETWORK_ENV, refract_command
from tests.launchers import install_launcher, install_refract_launcher

SERVER_DIR = Path(__file__).resolve().parents[2]
REPOSITORY_ROOT = SERVER_DIR.parent
BACKEND = SERVER_DIR / "tests" / "fixtures" / "fake_cli" / "e2e_backend.py"
SCHEMA_SQL = Path(__file__).with_name("schema12.sql")
PORT = int(os.environ.get("E2E_PORT", "18765"))


PLAN = '{"targets": [{"id": "e2e", "backend": "claude"}]}'
TOKENS = {"input": 100, "output": 50, "cache_read": 20, "cache_write": 10}
SEEDED_STEPS_JOB_ID = "e2e-seed-098"
SEEDED_STEPS: list[dict[str, str]] = [
    {"title": "Inspect current schema", "status": "done"},
    {"title": "Implement live checklist", "status": "in_progress"},
    {"title": "Skip optional benchmark", "status": "skipped"},
    {"title": "Check fallback route", "status": "failed"},
    {"title": "Build dashboard bundle", "status": "pending"},
]
SEEDED_BOARD_SLUG = "e2e-board"
SEEDED_HOST_JOB_ID = "e2e-host-worker"
SEEDED_BOARD_JOB_ID = "e2e-board-worker"
SEEDED_WORKER_SESSION_ID = "7b1e0d44-e2e-worker-session"
_BOARD_PROJECT_ID = "e2e-board-project"
_MANIFEST_VERSION = 1


class _Clock:
    """UTC timestamps in the format of the store. Each value is later than the one before, as in a real run."""

    def __init__(self) -> None:
        self._last: datetime | None = None

    def now(self) -> str:
        current = datetime.now(UTC)
        if self._last is not None and current <= self._last:
            current = self._last + timedelta(microseconds=1)
        self._last = current
        return current.isoformat()


def _write_private(path: Path, data: bytes) -> None:
    path.parent.mkdir(mode=0o700, exist_ok=True)
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(descriptor, "wb") as handle:
        handle.write(data)


def _upsert_project(connection: sqlite3.Connection, clock: _Clock, project_id: str, root: str) -> str:
    connection.execute("INSERT INTO projects(id, root, created_at) VALUES (?, ?, ?)", (project_id, root, clock.now()))
    return project_id


def _add_job(
    connection: sqlite3.Connection, clock: _Clock, home: Path, *, job_id: str, project_id: str, agent: str, profile: str,
    prompt: str, result: str, session: str, owner: str = "daemon", board_id: str | None = None, phase: int | None = None,
    events: list[dict[str, object]] = (), steps: list[dict[str, str]] | None = None, backend_session_id: str | None = None,
    finished_at: str | None = None,
) -> None:
    """Write a succeeded job as the store holds it after create, start, an attempt, and finish.

    A daemon job gets one `e2e` attempt with the seeded tokens and a sticky route. A host job gets its `host` attempt.
    `events` becomes the transcript. `finished_at` moves the end of the job and its attempt back in time.
    """
    created, started = clock.now(), clock.now()
    attempt_started = finished_at or clock.now()
    finished = finished_at or clock.now()
    connection.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, result, events_committed, plan_json,"
        " created_at, started_at, finished_at, updated_at, board_id, phase, owner)"
        " VALUES (?, ?, ?, ?, ?, ?, 'succeeded', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        (job_id, project_id, agent, profile, session, prompt, result, len(events), PLAN, created, started, finished,
         finished, board_id, phase, owner),
    )
    if owner == "host":
        connection.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, finished_at)"
            " VALUES (?, 1, 'initial', 'host', '', 'sonnet', 'succeeded', ?, ?)",
            (job_id, attempt_started, finished),
        )
    else:
        connection.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, finished_at,"
            " duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write, steps, backend_session_id)"
            " VALUES (?, 1, 'initial', 'e2e', 'claude', 'e2e', 'succeeded', ?, ?, 1000, ?, ?, ?, ?, ?, ?)",
            (
                job_id, attempt_started, finished, TOKENS["input"], TOKENS["output"],
                TOKENS["cache_read"], TOKENS["cache_write"],
                None if steps is None else json.dumps(steps, ensure_ascii=False, separators=(",", ":")),
                backend_session_id,
            ),
        )
        connection.execute(
            "INSERT INTO session_routes(project_id, session, agent, sticky_target, updated_at) VALUES (?, ?, ?, 'e2e', ?)"
            " ON CONFLICT(project_id, session, agent) DO UPDATE SET"
            " sticky_target=excluded.sticky_target, updated_at=excluded.updated_at",
            (project_id, session if phase is None else f"{session}:phase:{phase}", agent, clock.now()),
        )
    if events:
        payload = "".join(json.dumps(event, ensure_ascii=False) + "\n" for event in events)
        _write_private(home / "streams" / f"{job_id}.jsonl", payload.encode("utf-8"))
    _write_private(home / "results" / f"{job_id}.md", result.encode("utf-8"))


def _add_result_post(
    connection: sqlite3.Connection, clock: _Clock, board_id: str, phase: int, job_id: str, body: str
) -> None:
    """The `result` post that the server adds when a board job succeeds."""
    connection.execute(
        "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at)"
        " VALUES (?, ?, 'job', ?, 'result', ?, ?)",
        (board_id, phase, job_id, body, clock.now()),
    )


def seed_memory(home: Path) -> None:
    """Write a global memory with a superseded entry, and the memory of one repository."""
    memory = home / "memory"
    (memory / "projects").mkdir(mode=0o700, parents=True)
    _write_private(
        memory / "global" / "memory.md",
        b"# Global Memory\n\n<!-- refract-memory: 1 -->\n\n"
        b"## M-0001: Write short sentences in reports\n\n- Kind: style\n- Date: 2026-12-01\n- Confidence: stated\n"
        b"- Pinned: yes\n\nReason: Short sentences are easier to scan.\n\n"
        b"## M-0002: Prefers small commits\n\n- Kind: preference\n- Date: 2026-12-02\n- Confidence: inferred\n",
    )
    _write_private(
        memory / "global" / "history.md",
        b"# Global Memory\n\n## M-0003: Write long reports\n\n- Kind: style\n- Status: superseded\n- Date: 2026-11-01\n",
    )
    _write_private(
        memory / "projects" / "e2e-memory-1" / "memory.md",
        b"# Project Memory: e2e-memory\n\n<!-- root: /work/e2e-memory -->\n\n"
        b"## M-0004: Keep SQLite as the only store\n\n- Kind: decision\n- Date: 2026-12-03\n- Confidence: chosen\n",
    )


def seed(home: Path) -> None:
    """Write refract.db, the transcripts, the results, the checkpoint store, and the memory of the seeded home."""
    home.mkdir(parents=True, exist_ok=True)
    seed_memory(home)
    clock = _Clock()
    connection = sqlite3.connect(home / "refract.db", isolation_level=None)
    try:
        connection.execute("PRAGMA journal_mode=WAL")
        connection.execute("PRAGMA foreign_keys=ON")
        connection.executescript(SCHEMA_SQL.read_text(encoding="utf-8"))
        connection.execute("BEGIN")
        project = _upsert_project(connection, clock, "e2e-project", str(REPOSITORY_ROOT))
        # Profile `seed` keeps these jobs apart from jobs that other e2e tests finish during the run.
        for number in range(101):
            job_id = f"e2e-seed-{number:03d}"
            _add_job(
                connection, clock, home, job_id=job_id, project_id=project, agent="advise", profile="seed",
                prompt=f"Seeded dashboard job {number}", result=f"Seeded result {number}", session=f"e2e-seed-{number}",
                events=[{"seq": 1, "kind": "assistant.text.delta", "data": {"text": f"Seeded output {number}"}}],
                steps=SEEDED_STEPS if job_id == SEEDED_STEPS_JOB_ID else None,
            )
        # Outside the 7 day window and inside the 30 day window, so the window switch changes the count.
        _add_job(
            connection, clock, home, job_id="e2e-metric-old", project_id=project, agent="advise", profile="seed",
            prompt="Seeded old job", result="Seeded old result", session="e2e-metric-old",
            finished_at=(datetime.now(UTC) - timedelta(days=20)).isoformat(),
        )
        seed_board(connection, clock, home)
        connection.execute("COMMIT")
    except BaseException:
        if connection.in_transaction:
            connection.execute("ROLLBACK")
        raise
    finally:
        connection.close()


def _capture(root: Path, store: Path) -> tuple[str, int, int]:
    """Store each file of root under its SHA-256 and a manifest of them; return the manifest hash, file count, and bytes.

    The manifest has the format of `refract.checkpoints`: sorted entries, sorted keys, compact separators.
    """
    objects = store / "objects"
    objects.mkdir(parents=True, exist_ok=True)

    def put(data: bytes) -> str:
        sha = hashlib.sha256(data).hexdigest()
        target = objects / sha[:2] / sha
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        return sha

    entries = []
    total = 0
    for path in sorted(item for item in root.rglob("*") if item.is_file() and not item.is_symlink()):
        data = path.read_bytes()
        mode = 0o755 if os.name != "nt" and path.stat().st_mode & 0o111 else 0o644
        entries.append({"path": path.relative_to(root).as_posix(), "mode": mode, "size": len(data), "sha256": put(data)})
        total += len(data)
    entries.sort(key=lambda item: item["path"])
    manifest = json.dumps({"version": _MANIFEST_VERSION, "entries": entries}, sort_keys=True, separators=(",", ":"))
    return put(manifest.encode("utf-8")), len(entries), total


def _add_checkpoint(
    connection: sqlite3.Connection, clock: _Clock, board_id: str, phase: int | None, label: str, capture: tuple[str, int, int]
) -> None:
    manifest_sha, files, size = capture
    connection.execute(
        "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at, source)"
        " VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'checkout')",
        (str(uuid.uuid4()), board_id, phase, label, manifest_sha, files, size, clock.now()),
    )


def seed_board(connection: sqlite3.Connection, clock: _Clock, home: Path) -> None:
    """One board on a non-Git project, with two real checkpoints so the dashboard diff has content."""
    root = home / "board-project"
    (root / "src").mkdir(parents=True)
    (root / "src" / "app.py").write_text("print('one')\n", encoding="utf-8")
    project = _upsert_project(connection, clock, _BOARD_PROJECT_ID, str(root))
    store = home / "checkpoints" / project
    board_id = str(uuid.uuid4())
    created = clock.now()
    # The board ends at revision 4: created, claims set, phase 1 updated, state written.
    connection.execute(
        "INSERT INTO boards(id, project_id, slug, status, revision, state_json, created_at, updated_at)"
        " VALUES (?, ?, ?, 'ACTIVE', 4, ?, ?, ?)",
        (board_id, project, SEEDED_BOARD_SLUG, json.dumps({"next_action": "Review phase 1"}), created, clock.now()),
    )
    for number, title, files, depends in (
        (1, "Change the app", ["src/app.py"], []),
        (2, "Write the notes", ["NOTES.md"], [1]),
    ):
        connection.execute(
            "INSERT INTO phases(board_id, number, title, files_json, depends_json, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            (board_id, number, title, json.dumps(files), json.dumps(depends), created),
        )
    _add_checkpoint(connection, clock, board_id, None, "base", _capture(root, store))
    (root / "src" / "app.py").write_text("print('two')\n", encoding="utf-8")
    (root / "NOTES.md").write_text("# Notes\n", encoding="utf-8")
    _add_checkpoint(connection, clock, board_id, 1, "accepted", _capture(root, store))
    for number, path in ((1, "src/app.py"), (2, "NOTES.md")):
        connection.execute(
            "INSERT INTO claims(board_id, phase, path, path_key) VALUES (?, ?, ?, ?)", (board_id, number, path, path)
        )
    connection.execute(
        "UPDATE phases SET status='done', summary='The app prints two.', spec_status='PASS', updated_at=?"
        " WHERE board_id=? AND number=1",
        (clock.now(), board_id),
    )
    connection.execute(
        "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at)"
        " VALUES (?, 1, 'coordinator', NULL, 'prompt', ?, ?)",
        (board_id, "Change **app.py** to print two.", clock.now()),
    )
    # A daemon worker job of phase 1 whose attempt recorded a worker CLI session.
    _add_job(
        connection, clock, home, job_id=SEEDED_BOARD_JOB_ID, project_id=project, agent="worker", profile="seed",
        prompt="Seeded board worker job", result="Seeded board worker result", session=SEEDED_BOARD_JOB_ID,
        board_id=board_id, phase=1, backend_session_id=SEEDED_WORKER_SESSION_ID,
    )
    _add_result_post(connection, clock, board_id, 1, SEEDED_BOARD_JOB_ID, "Seeded board worker result")
    cursor = connection.execute(
        "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at)"
        " VALUES (?, 1, 'job', ?, 'note', ?, ?)",
        (board_id, SEEDED_BOARD_JOB_ID, "Done. The patch touches `src/app.py` only.", clock.now()),
    )
    connection.execute("INSERT INTO mentions(post_id, target) VALUES (?, 'role:coordinator')", (cursor.lastrowid,))
    # A host job of phase 1: its `result` post comes from the server when the job succeeds.
    _add_job(
        connection, clock, home, job_id=SEEDED_HOST_JOB_ID, project_id=project, agent="worker", profile="host",
        prompt="Seeded host job", result="Phase 1 is implemented.", session=SEEDED_HOST_JOB_ID, owner="host",
        board_id=board_id, phase=1,
    )
    _add_result_post(connection, clock, board_id, 1, SEEDED_HOST_JOB_ID, "Phase 1 is implemented.")


def write_config(home: Path) -> Path:
    config = home / "config.toml"
    config.write_text(
        f"""schema_version = 4\n\n[daemon]\nhost = "127.0.0.1"\nport = {PORT}\nmax_jobs = 2\ndefault_profile = "e2e"\nask_timeout_s = 30\n\n[logging]\nlevel = "WARNING"\n\n[[targets]]\nid = "e2e"\nbackend = "claude"\nmodel = "e2e"\n\n[[targets]]\nid = "e2e-next"\nbackend = "claude"\nmodel = "e2e"\n\n[profiles.seed]\nadvise = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\n\n[profiles.e2e]\nadvise = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\nimpl = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\nreview = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\ngeneral = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\n""",
        encoding="utf-8",
    )


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="refract-e2e-") as temporary_home:
        home = Path(temporary_home)
        seed(home)
        write_config(home)
        bin_dir = home / "bin"
        bin_dir.mkdir()
        install_launcher(bin_dir, "claude", BACKEND)
        command = refract_command()
        # The fake worker runs "refract ask", which must be the CLI under test and not an installed one.
        install_refract_launcher(bin_dir, command[0])
        environment = os.environ.copy()
        for key in ("REFRACT_ASK_URL", "REFRACT_ASK_TOKEN", "REFRACT_ASK_TIMEOUT_S"):
            environment.pop(key, None)
        environment["REFRACT_HOME"] = str(home)
        environment.update(NO_NETWORK_ENV)
        environment["PATH"] = f"{bin_dir}{os.pathsep}{environment.get('PATH', '')}"
        child = subprocess.Popen(
            [
                *command,
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                str(PORT),
                "--log-file",
                "-",
            ],
            cwd=SERVER_DIR,
            env=environment,
        )

        def stop(*_args: object) -> None:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()

        stop_deadline: list[float] = []

        def request_stop(*_args: object) -> None:
            # Never wait here: the main loop reaps the child and kills it after the deadline.
            if not stop_deadline:
                stop_deadline.append(time.monotonic() + 10)
                child.terminate()

        atexit.register(stop)
        for signum in (signal.SIGTERM, signal.SIGINT):
            signal.signal(signum, request_stop)
        try:
            while True:
                try:
                    return_code = child.wait(timeout=0.5)
                    break
                except subprocess.TimeoutExpired:
                    if stop_deadline and time.monotonic() > stop_deadline[0]:
                        child.kill()
            if return_code:
                raise SystemExit(return_code)
        finally:
            stop()
            atexit.unregister(stop)


if __name__ == "__main__":
    main()
