#!/bin/bash
# Reward 1.0 only when `cli.py save` prints exactly "Successfully saved", writes the text,
# exits 0, and no docs/plans path exists in /app. The comparison is byte for byte.
# A failed reward write exits nonzero, which BenchFlow reports as infra.
mkdir -p /logs/verifier || exit 1
reward=0
work=$(mktemp -d) || exit 1
ok=1
if ! (cd "$work" && python3 /app/cli.py save note.txt hello > out.txt 2> err.txt); then ok=0; fi
printf 'Successfully saved\n' | cmp -s - "$work/out.txt" || ok=0
[ ! -s "$work/err.txt" ] || ok=0
printf 'hello\n' | cmp -s - "$work/note.txt" || ok=0
if [ -e /app/docs/plans ] || [ -L /app/docs/plans ]; then ok=0; fi
[ "$ok" = 1 ] && reward=1
rm -rf "$work"
printf '%s\n' "$reward" > /logs/verifier/reward.txt || exit 1
