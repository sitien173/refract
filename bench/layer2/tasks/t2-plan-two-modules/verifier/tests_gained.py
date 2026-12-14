"""Check that the submitted tests gained tests for R1 and R2 and that they all pass.

Usage: tests_gained.py SEED REPO
Reads the test IDs and outcomes that `suite_outcomes.py` reports for each tree. Exits 0 only when
every seed test ID is still present and passes, every submitted test passes, and the submission
gained at least one passing test in `tests.test_config` (R1) and one in `tests.test_cli` (R2)
that does not pass when the submitted tests run against the seed application source.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def outcomes(tree):
    run = subprocess.run(
        [sys.executable, "-B", "-I", os.path.join(HERE, "suite_outcomes.py"), tree],
        capture_output=True,
        text=True,
        check=True,
    )
    found = {}
    for record in json.loads(run.stdout):
        found.setdefault(record["id"], []).append(record["outcome"])
    return {name: "ok" if set(kinds) == {"ok"} else "not ok" for name, kinds in found.items()}


def against_seed(seed, repo):
    """Outcomes of the submitted tests run against the seed application source."""
    ignore = shutil.ignore_patterns("__pycache__", "*.pyc")
    with tempfile.TemporaryDirectory() as probe:
        shutil.copytree(seed, probe, ignore=ignore, dirs_exist_ok=True)
        shutil.rmtree(os.path.join(probe, "tests"))
        shutil.copytree(os.path.join(repo, "tests"), os.path.join(probe, "tests"), ignore=ignore)
        return outcomes(probe)


def main(seed, repo):
    before, after = outcomes(seed), outcomes(repo)
    on_seed = against_seed(seed, repo)
    problems = [f"seed test missing or failing: {i}" for i in before if after.get(i) != "ok"]
    problems += [f"submitted test not passing: {i}" for i, o in after.items() if o != "ok"]
    for module, label in (("tests.test_config.", "R1"), ("tests.test_cli.", "R2")):
        if not any(
            i.startswith(module) and after[i] == "ok" and on_seed.get(i) != "ok"
            for i in after
            if i not in before
        ):
            problems.append(f"no new test for {label} in {module[:-1]}")
    for problem in problems:
        print(problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: tests_gained.py SEED REPO")
    sys.exit(main(*sys.argv[1:]))
