"""Record the golden responses: run the scenario against the server that `refract_command()` starts.

Run from the server directory:

    uv run python -m tests.golden.record

The command replaces the files in `tests/golden/responses/`. Run it only against the reference (Python) server,
and review the diff of the saved files. The saved files hold no machine-specific text: the scenario scrubs it.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import tempfile
from pathlib import Path

from tests.contract.conftest import ContractDaemon
from tests.golden.scenario import Step, run_scenario

RESPONSES_DIR = Path(__file__).resolve().parent / "responses"


def step_document(step: Step) -> dict[str, object]:
    return {"name": step.name, "kind": step.kind, "request": step.request, "response": step.response}


def dump(document: dict[str, object]) -> str:
    return json.dumps(document, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def write_steps(steps: list[Step], directory: Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for stale in directory.glob("*.json"):
        stale.unlink()
    for step in steps:
        (directory / f"{step.name}.json").write_text(dump(step_document(step)), encoding="utf-8", newline="\n")


def record_steps() -> list[Step]:
    """Start a daemon on an empty home, run the scenario, and stop only that daemon."""
    with tempfile.TemporaryDirectory(prefix="refract-golden-", ignore_cleanup_errors=True) as temporary:
        daemon = ContractDaemon(Path(temporary))
        daemon.start()
        try:
            return asyncio.run(run_scenario(daemon))
        finally:
            daemon.stop(kill=True)


def main() -> None:
    parser = argparse.ArgumentParser(description="Record the golden responses of the server under test.")
    parser.add_argument("--out", type=Path, default=RESPONSES_DIR, help="Directory for the response files.")
    arguments = parser.parse_args()
    steps = record_steps()
    write_steps(steps, arguments.out)
    print(f"Wrote {len(steps)} responses to {arguments.out}")


if __name__ == "__main__":
    main()
