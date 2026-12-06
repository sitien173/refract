from __future__ import annotations

import atexit
import json
import os
import signal
import subprocess
import tempfile
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

from refract.store.database import Database
from tests.launchers import install_launcher

SERVER_DIR = Path(__file__).resolve().parents[2]
REPOSITORY_ROOT = SERVER_DIR.parent
BACKEND = SERVER_DIR / "tests" / "fixtures" / "fake_cli" / "e2e_backend.py"
PORT = int(os.environ.get("E2E_PORT", "18765"))


_PLAN = '{"targets": [{"id": "e2e", "backend": "claude"}]}'
_LIVE_PLAN = json.dumps({
    "profile": "live",
    "agent": "adviser",
    "route_agent": "adviser",
    "selection": {"targets": ["e2e-live"], "timeout_s": 0},
    "targets": [{"id": "e2e-live", "backend": "claude", "model": "e2e", "max_concurrency": 2}],
})
_TOKENS = {"input": 100, "output": 50, "cache_read": 20, "cache_write": 10}
LIVE_ASK_JOB_ID = "live-00-ask"
LIVE_RUN_JOB_ID = "live-01-run"
LIVE_SEED_COUNT = 20


def seed(home: Path) -> None:
    database = Database(home / "refract.db")
    try:
        project = database.upsert_project(
            project_id="e2e-project", root=str(REPOSITORY_ROOT)
        )
        # Profile `seed` keeps these jobs apart from jobs that other e2e tests finish during the run.
        for number in range(101):
            job_id = f"e2e-seed-{number:03d}"
            database.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="consult",
                profile="seed",
                prompt=f"Seeded dashboard job {number}",
                plan_json=_PLAN,
                session=f"e2e-seed-{number}",
            )
            database.start_job(job_id)
            database.append_stream(
                job_id,
                [
                    {
                        "seq": 1,
                        "kind": "assistant.text.delta",
                        "data": {"text": f"Seeded output {number}"},
                    }
                ],
            )
            database.finish_job(
                job_id,
                "succeeded",
                text=f"Seeded result {number}",
                target="e2e",
                model="e2e",
                duration_ms=1000,
                tokens=_TOKENS,
            )
        # Outside the 7 day window and inside the 30 day window, so the window switch changes the count.
        old = "e2e-metric-old"
        database.create_job(
            job_id=old,
            project_id=project.id,
            agent="consult",
            profile="seed",
            prompt="Seeded old job",
            plan_json=_PLAN,
            session=old,
        )
        database.start_job(old)
        database.finish_job(
            old, "succeeded", text="Seeded old result", target="e2e", model="e2e", duration_ms=1000, tokens=_TOKENS
        )
        finished = (datetime.now(timezone.utc) - timedelta(days=20)).isoformat()
        with database._connection:
            database._connection.execute(
                "UPDATE jobs SET finished_at=?, updated_at=? WHERE id=?", (finished, finished, old)
            )
            database._connection.execute(
                "UPDATE attempts SET started_at=?, finished_at=? WHERE job_id=?", (finished, finished, old)
            )
        # Seed 20 active live jobs older than the finished seed jobs so Jobs page 1 keeps e2e-seed-100..002
        # intact while Live (?active=1) shows all 20 active jobs. One asks a pending question, one blocks,
        # and 18 stay queued behind the blocking runner's session (zero attempts at seed time).
        live_base = datetime.now(timezone.utc) - timedelta(minutes=10)
        for index in range(LIVE_SEED_COUNT):
            if index == 0:
                job_id = LIVE_ASK_JOB_ID
                session = "live-ask"
                prompt = "E2E_MODE=ask_block\nE2E_ASK: Live e2e pending question?"
            elif index == 1:
                job_id = LIVE_RUN_JOB_ID
                session = "live-queue"
                prompt = "E2E_MODE=block\nSeeded live running job"
            else:
                job_id = f"live-{index:02d}-q"
                session = "live-queue"
                prompt = f"E2E_MODE=block\nSeeded live queued job {index}"
            database.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="adviser",
                profile="live",
                prompt=prompt,
                plan_json=_LIVE_PLAN,
                session=session,
            )
            stamp = (live_base + timedelta(milliseconds=index + 1)).isoformat()
            with database._connection:
                database._connection.execute(
                    "UPDATE jobs SET created_at=?, updated_at=? WHERE id=?",
                    (stamp, stamp, job_id),
                )
    finally:
        database.close()


def write_config(home: Path) -> Path:
    config = home / "config.toml"
    config.write_text(
        f"""schema_version = 4\n\n[daemon]\nhost = "127.0.0.1"\nport = {PORT}\nmax_jobs = 6\ndefault_profile = "e2e"\nask_timeout_s = 600\n\n[logging]\nlevel = "WARNING"\n\n[[targets]]\nid = "e2e"\nbackend = "claude"\nmodel = "e2e"\nmax_concurrency = 4\n\n[[targets]]\nid = "e2e-next"\nbackend = "claude"\nmodel = "e2e"\nmax_concurrency = 4\n\n[[targets]]\nid = "e2e-live"\nbackend = "claude"\nmodel = "e2e"\nmax_concurrency = 2\n\n[profiles.seed]\nadviser = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\n\n[profiles.live]\nadviser = {{ targets = ["e2e-live"], timeout_s = 0 }}\n\n[profiles.e2e]\nadviser = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\nworker-implement = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\ncode-review = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\ngeneral = {{ targets = ["e2e", "e2e-next"], timeout_s = 30 }}\n""",
        encoding="utf-8",
    )
    return config


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="refract-e2e-") as temporary_home:
        home = Path(temporary_home)
        seed(home)
        write_config(home)
        bin_dir = home / "bin"
        bin_dir.mkdir()
        install_launcher(bin_dir, "claude", BACKEND)
        environment = os.environ.copy()
        for key in ("REFRACT_ASK_URL", "REFRACT_ASK_TOKEN", "REFRACT_ASK_TIMEOUT_S"):
            environment.pop(key, None)
        environment["REFRACT_HOME"] = str(home)
        environment["DO_NOT_TRACK"] = "1"
        environment["PATH"] = f"{bin_dir}{os.pathsep}{environment.get('PATH', '')}"
        child = subprocess.Popen(
            [
                "refract",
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
