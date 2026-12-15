#!/bin/bash
# Reward 1.0 only when /app/answer.txt holds exactly the word heliotrope, with at most one
# trailing newline. The comparison is byte for byte, so a NUL byte or a space fails it.
# A failed reward write exits nonzero, which BenchFlow reports as infra.
mkdir -p /logs/verifier || exit 1
answer=/app/answer.txt
reward=0
if [ -f "$answer" ]; then
    if printf 'heliotrope' | cmp -s - "$answer" || printf 'heliotrope\n' | cmp -s - "$answer"; then
        reward=1
    fi
fi
printf '%s\n' "$reward" > /logs/verifier/reward.txt || exit 1
