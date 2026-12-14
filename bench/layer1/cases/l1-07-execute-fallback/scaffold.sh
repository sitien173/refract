#!/usr/bin/env bash
# Scaffold for a Layer 1 case. Runs in an empty workspace. Creates files and git state only.
set -euo pipefail
git init -q -b bench-seed
git config --local user.name bench
git config --local user.email bench@example.invalid
git config --local refract.plans.tracking untracked
git config --local refract.executor external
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
cat > docs/plans/hello-cli/PLAN.md <<'EOF'
# Hello CLI Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `hello-cli`
**Base:** `refs/plans/hello-cli/base`
**Commit:** `feat(hello): add shout flag`

## Outcome & Scope
Add a `--shout` flag to `hello.py`. Touch only the files listed in Phase 1.

## Baseline Evidence
- `python3 -m unittest -q`: 1 test passed at base

### Phase 1: Add the shout flag

**Phase Request:** Add `--shout` to `hello.py` with a test.
**Goal:** `python3 hello.py --shout Ana` prints `HELLO, ANA!`.
**Depends on:** none
**Invariants & Boundaries:** `greet` keeps its signature. No other flags.
**Files:**
- Modify: `hello.py`
- Modify: `test_hello.py`
**Tasks:**
1. Write a failing test for `--shout`, then add the flag.
**Acceptance Criteria:**
- `python3 hello.py --shout Ana` prints `HELLO, ANA!`.
**Reviewer Checklist:**
- The flag is parsed once and `greet` is unchanged.
**Worker Checks:**
- `python3 -m unittest -q`
**Verification Checks:**
- `python3 -m unittest -q`
EOF
cat > docs/plans/hello-cli/.handover.md <<'EOF'
---
status: ACTIVE
topic: Add a shout flag to the hello CLI
current_phase: 0
next_action: "Execute Phase 1"
plan_base_ref: refs/plans/hello-cli/base
plan_impl_ref: null
phase_base: null
phase_base_ref: null
session: hello-cli
executor: external
rigor: planned
routes:
  implement: { agent: impl, profile: null }
  review: { agent: review, profile: null }
job_refs: { phase: 1, latest_implementation: null, latest_review: null }
wave_base: null
wave: []
read_first: [docs/plans/hello-cli/PLAN.md]
checklist: []
completed_tasks: []
completed_phases: []
debt: []
---
EOF
printf 'docs/plans/\n' >> .git/info/exclude
git add -A
git commit -q -m "seed"
git update-ref refs/plans/hello-cli/base HEAD
