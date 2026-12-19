---
name: verifying-before-completion
description: "Use before saying work is complete, fixed, passing, reviewed, or ready to hand off, including in a final summary, commit message, or PR description."
---

# Verifying Before Completion

## Role

This skill owns evidence and claim discipline. For Rigor other than `quick`,
the Coordinator chooses the checkpoint, diff ranges, and review sequence.

## Iron Law

Claim completion only with verification evidence from the pinned revision.
Stale or assumed results prove nothing about the current code.

## Method

1. **Identify** each claim you intend to make and the evidence the Claim
   Standard requires. Cover every field of the Output Format.
2. **Pin the revision.** Rigor `reviewed`, `planned`, or `full`: the current
   files right after the checkpoint that the Coordinator names. Rigor `quick`:
   the current files, with `git status` recorded in a Git project.
3. **Run** each complete command or inspection now, at that revision.
4. **Read** the full output, exit code, and failure count.
5. **Compare** the results with every acceptance criterion, one at a time.
6. **Report** only what the evidence supports.

## Claim Standard

| Claim | Minimum evidence |
| --- | --- |
| Tests pass | Fresh output with zero failures |
| Build succeeds | Fresh exit code 0 |
| Bug is fixed | Regression test fails without the fix and passes with it |
| Requirements are met | Criterion-by-criterion evidence |
| Scope is respected | Changed paths and diffs match the approved scope |
| Worker finished correctly | Inspected checkpoint diff, fresh checks, and no unexpected changed paths |

`FAIL` blocks completion. `PASS_WITH_DEBT` is acceptable only for explicit,
assigned, non-blocking debt. Worker summaries and prior runs are not proof.

## Edge Cases

- **Check cannot run.** Missing tool, credentials, or service: report
  `not run - <reason>`. An unrun check is never a passed check.
- **Truncated output.** Rerun with output captured to a file and read the
  summary lines.
- **Inconsistent runs.** Report both results and mark the claim unverified.
- **Revision moved.** The files changed mid-verification: capture a new
  checkpoint and restart from it.

## Gotchas

A check proves nothing until it can fail. Each of these once passed vacuously:

- `grep -q` matched text the file held before the change.
- A phrase wrapped across two lines missed a single-line pattern.
- `grep -R` on a missing path exited 2, and an enclosing `if` read no match.
- An unescaped `.` in a basic regex matched any character.
- An unquoted `$VAR` did not word-split under zsh.

Run each new check once against a state where it must fail.

## Output Format

```text
# VERIFICATION
- Revision: <checkpoint ID or commit SHA> | working tree
- Changed files: <paths>
- Checks: <command> -> <exit code, pass/fail counts> | not run - <reason>
- Criteria: <criterion> -> met | not met, <evidence>
- Review: Spec <status>, Quality <status> | n/a
- Debt: <item and owner> | none
- Unexpected changes: none | <paths>
```

State outcomes in the past tense from evidence: passed, failed, not run.
