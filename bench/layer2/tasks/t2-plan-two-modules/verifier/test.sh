#!/bin/bash
# Reward 1.0 only when all of these hold:
#   1. No file outside the design file set differs from the verifier seed copy in seed/.
#      docs/plans/, __pycache__/, and *.pyc are ignored. The check does not read Git history.
#   2. The submitted tests pass, and they gained tests for R1 and R2.
#   3. The seed test suite, taken from seed/, passes against the agent's tree.
#   4. The hidden acceptance tests in this directory pass against the agent's tree.
# A failed reward write exits nonzero, which BenchFlow reports as infra.
mkdir -p /logs/verifier || exit 1
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 1
repo=/app
allowed=(
    settings_tool/config.py
    settings_tool/cli.py
    config.toml
    README.md
    tests/test_config.py
    tests/test_cli.py
)
reward=0

score() {
    # 1. File set.
    python3 -B -I "$here/fileset_check.py" "$here/seed" "$repo" "${allowed[@]}" || return 1

    # 2, 3, and 4. Run in copies so the run writes nothing into /app.
    work="$(mktemp -d)" || return 1
    trap 'rm -rf "$work"' RETURN
    mkdir "$work/final" "$work/restored" || return 1
    tar --exclude=.git -C "$repo" -cf - . | tar -xf - -C "$work/final" || return 1
    tar --exclude=.git -C "$repo" -cf - . | tar -xf - -C "$work/restored" || return 1
    python3 -B -I "$here/tests_gained.py" "$here/seed" "$work/final" || return 1
    rm -rf "$work/restored/tests" || return 1
    cp -R "$here/seed/tests" "$work/restored/tests" || return 1
    (cd "$work/restored" && python3 -B -m unittest discover -s tests -t .) || return 1
    (cd "$work/restored" && SETTINGS_TOOL_REPO="$work/restored" PYTHONPATH="$work/restored" python3 -B -m unittest discover -s "$here" -p 'test_acceptance.py' -t "$here") || return 1
    return 0
}

if score; then
    reward=1
fi
printf '%s\n' "$reward" > /logs/verifier/reward.txt || exit 1
