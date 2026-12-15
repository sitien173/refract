#!/bin/bash
# Reward: the share of the 4 hidden check groups in check.py that pass, from 0 to 1.
# The checks run on a copy of /app, so they write nothing into /app.
# A failed reward write exits nonzero, which BenchFlow reports as infra.
mkdir -p /logs/verifier || exit 1
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 1
work="$(mktemp -d)" || exit 1
reward=0
if tar --exclude=.git --exclude=__pycache__ -C /app -cf - . | tar -xf - -C "$work"; then
    out="$(python3 -B -I "$here/check.py" "$work" "$here/seed_tests")"
    printf '%s\n' "$out"
    last="$(printf '%s\n' "$out" | tail -n 1)"
    if [[ "$last" =~ ^(0|1)(\.[0-9]+)?$ ]]; then
        reward="$last"
    fi
fi
printf '%s\n' "$reward" > /logs/verifier/reward.txt || exit 1
