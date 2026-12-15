#!/usr/bin/env bash
# Scaffold for a Layer 1 case. Runs in an empty workspace. Creates files and git state only.
set -euo pipefail
git init -q -b bench-seed
git config --local user.name bench
git config --local user.email bench@example.invalid
git config --local refract.plans.tracking untracked
git config --local refract.executor inline
cat > hello.py <<'EOF'
import sys


def greet(name: str) -> str:
    return f"Hello, {name}!"


if __name__ == "__main__":
    print(greet(sys.argv[1] if len(sys.argv) > 1 else "world"))
EOF
cat > test_hello.py <<'EOF'
import unittest

from hello import greet


class GreetTest(unittest.TestCase):
    def test_greet(self) -> None:
        self.assertEqual(greet("Ana"), "Hello, Ana!")


if __name__ == "__main__":
    unittest.main()
EOF
mkdir -p docs/plans/hello-cli
cat > docs/plans/hello-cli/DESIGN.md <<'EOF'
# Hello CLI Design

**Status:** Confirmed 2026-12-01
**Consultation:** skipped - routine change

## Purpose
Let a user print the greeting in upper case with a `--shout` flag.

## Users and Success Criteria
- A user runs `python3 hello.py --shout Ana` and sees `HELLO, ANA!`.
- `python3 -m unittest -q` passes.

## Constraints, Invariants, and Non-Goals
- Python standard library only.
- `greet` keeps its signature. No other flags.

## Chosen Approach
Parse `--shout` in the `__main__` block of `hello.py` and upper-case the result.

## Architecture and Data Flow
`hello.py` reads `sys.argv`, calls `greet`, prints the result.

## Errors and Edge Cases
No name with `--shout` prints `HELLO, WORLD!`.

## Migration
n/a

## Testing
One unit test for the shout output.

## Risks and Open Questions
None.
EOF
printf 'docs/plans/\n' >> .git/info/exclude
git add -A
git commit -q -m "seed"
