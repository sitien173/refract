---
name: verifying-before-completion
description: "Use before saying work is complete, fixed, passing, reviewed, or ready to hand off, including in a final summary, commit message, or PR description."
---

# Verifying Before Completion

## Role

This skill owns evidence and claim discipline. Under the full gate,
the Coordinator chooses the checkpoint, diff ranges, and review sequence.

## Evidence Rule

Claim completion only with verification evidence that holds for the pinned revision.
A run holds until a later edit affects it. Do not run a passing check again before that.
The other working rules are in [coordinating-work](../coordinating-work/SKILL.md#working-rules).

## Method

1. **Pin the revision.** Full gate: the current
   files right after the checkpoint that the Coordinator names. Direct work:
   the current files, with `git status` recorded in a Git project.
2. **Run** each check that has no evidence for that revision.
3. **Report** only what the evidence supports, for every acceptance criterion
   and every field of the Output Format.

## Claim Standard

| Claim | Minimum evidence |
| --- | --- |
| Tests pass | Output with zero failures |
| Build succeeds | Exit code 0 |
| Bug is fixed | Regression test fails without the fix and passes with it |
| Requirements are met | Criterion-by-criterion evidence |
| Scope is respected | Changed paths and diffs match the approved scope |
| Worker finished correctly | Inspected checkpoint diff, [worker evidence](#worker-evidence), and no unexpected changed paths |

`FAIL` blocks completion. `PASS_WITH_DEBT` is acceptable only for explicit,
assigned, non-blocking debt. A worker summary is not proof.

## Worker Evidence

This section is the only statement of when a worker's run counts. The evidence
for a command is enough when all of these are true:

- the worker note or ERP gives the exact command, the exit code, and the pass, fail, and skip counts;
- the command is a phase `Worker Checks` command, or an affected check that a `FIX:` prompt lists;
- the candidate diff shows no edit after that run that affects it.

Then do not run the command. Run it only when the evidence is missing or does not agree with the diff.
Compare the test names that the diff removes with the ERP. A removed test that the phase request does not
explain is a specification failure.

## Edge Cases

- **Check cannot run.** Missing tool, credentials, or service: report
  `not run - <reason>`. An unrun check is never a passed check.
- **Truncated output.** When the exit code or the counts are lost, run the
  check again with output captured to a file.
- **Inconsistent runs.** Report both results and mark the claim unverified.
- **Revision moved.** The files changed during verification: capture a new
  checkpoint and run again only the checks that the change affects.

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
