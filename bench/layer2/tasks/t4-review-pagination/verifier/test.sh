#!/bin/bash
# Reward 1.0 only when both hold against /app. Any other result is 0.
#   1. The visible suite (`python3 -m unittest` in a copy of /app without .git and docs/plans/)
#      passes and runs at least one test.
#   2. Every hidden test passes.
# A failed reward write exits nonzero, which BenchFlow reports as infra.
set -o pipefail
mkdir -p /logs/verifier || exit 1
reward=0

score() {
    work="$(mktemp -d)" || return 1
    trap 'rm -rf "$work"' RETURN
    tar --exclude=./.git --exclude=./docs/plans -C /app -cf - . | tar -xf - -C "$work" || return 1
    (cd "$work" && PYTHONDONTWRITEBYTECODE=1 python3 -m unittest > /logs/verifier/visible.log 2>&1) || return 1
    grep -Eq '^Ran [1-9][0-9]* tests? in ' /logs/verifier/visible.log || return 1
    (cd /app && PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s /verifier -p 'test_hidden.py' \
        > /logs/verifier/hidden.log 2>&1) || return 1
    return 0
}

if score; then
    reward=1
fi
printf '%s\n' "$reward" > /logs/verifier/reward.txt || exit 1
