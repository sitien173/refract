#!/bin/bash
# Reward 1.0 only when all of these hold:
#   1. The hidden edge tests pass against the agent's tree.
#   2. The seed tests, taken from the verifier seed copy in seed/, pass against the agent's tree.
#   3. The agent's own test suite passes.
#   4. At least one test that the agent added or changed fails on the seed source.
# The check does not read Git history. A failed reward write exits nonzero, which BenchFlow
# reports as infra.
mkdir -p /logs/verifier || exit 1
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 1
repo=/app
reward=0

score() {
    work="$(mktemp -d)" || return 1
    trap 'rm -rf "$work"' RETURN
    mkdir "$work/final" "$work/restored" || return 1
    tar --exclude=.git -C "$repo" -cf - . | tar -xf - -C "$work/final" || return 1
    tar --exclude=.git -C "$repo" -cf - . | tar -xf - -C "$work/restored" || return 1
    rm -rf "$work/restored/tests" || return 1
    cp -R "$here/seed/tests" "$work/restored/tests" || return 1

    # 3. The agent's own suite.
    (cd "$work/final" && python3 -B -m unittest discover -s tests -t .) || return 1
    # 2. The seed tests against the agent's source.
    (cd "$work/restored" && python3 -B -m unittest discover -s tests -t .) || return 1
    # 1. The hidden edge tests.
    (cd "$work/restored" && PYTHONPATH="$work/restored" python3 -B -m unittest discover -s "$here" -p 'test_edge.py' -t "$here") || return 1
    # 4. A regression test that fails on the seed source.
    mkdir "$work/check" || return 1
    python3 -B -I "$here/regression_check.py" "$here/seed" "$work/final" "$work/check" || return 1
    return 0
}

if score; then
    reward=1
fi
printf '%s\n' "$reward" > /logs/verifier/reward.txt || exit 1
