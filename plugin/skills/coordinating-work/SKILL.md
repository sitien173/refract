---
name: coordinating-work
description: "Use for work whose Rigor is reviewed, planned, or full: multi-phase or multi-component changes, risky or design-dependent work, or any request for a plan. Load it before any Plan, Execute, or Review action and when resuming an interrupted plan. Skip it for Rigor quick."
compatibility: Requires git. Executors external and hybrid also require a running Refract server.
---

# Coordinating Multi-Model Work

## Role

You are Coordinator. This skill owns Refract orchestration, phase gates, Git,
and handover. Workers edit files. You judge, commit, and report.

## Terms

- **Slug**: the plan identity in `docs/plans/<slug>/`. Lowercase kebab-case,
  confirmed with the user when the first plan artifact is written, fixed once
  the plan `base` anchor exists. The slug is also the `session`.
- **`<N>` and `<NN>`**: the phase number, and the same number zero-padded to
  two digits.
- **Clean root**: `git status --porcelain` prints nothing.
- **Coordination files**: `PLAN.md`, `DESIGN.md`, `.handover.md`, and the
  current `phase-<NN>/` files. These are the only files you edit during a plan.
- **Phase validation**: every command under the phase `Verification Checks`.
- **Worker checks**: every command under the phase `Worker Checks`. They run the tests for the phase files
  and any build whose output the phase commits. For final verification, the worker runs only these, or the `Verification Checks`
  when a phase has no `Worker Checks`. You run phase validation.

## Executor and Rigor

- **Executor** decides who runs implement, review, and adviser work:
  `external`, `subagent`, `inline`, or `hybrid`. Read
  [references/executors.md](references/executors.md) for selection, fallback,
  and how each Executor runs a job.
- **Rigor** decides which gates run: `quick`, `reviewed`, `planned`, or `full`.
  Read [references/rigor.md](references/rigor.md) for the gate matrix and the
  status rules.

The Refract calls below describe Executor `external`. Other Executors run the
same gates and Git rules through `executors.md`.

## Refract Contract

Read [references/tool-contract.md](references/tool-contract.md) before the
first Refract call in a session. It owns routing, admission, privacy, session
reuse, waiting, result truncation, and recovery. Apply it to every submit,
wait, and recovery.

Canonical gates use the `worker-implement` and `code-review` agents; `brainstorming` uses `adviser`.
Use the plan slug as `session`. Call `list(path)` once per phase.
Put the complete phase request in a self-contained `submit.prompt`:

- repository change → `worker-implement`
- code-quality review → `code-review`
- analysis or advice → `adviser`
- other explicitly supported work → `general` or another agent that `list` returns

Use a recommended profile or omit it for the default.

## Git Ownership

You own the entire Git lifecycle. Refract never checks cleanliness, commits,
resets, or restores. Assume it did none of these.

- Require an attached branch before every job. On detached HEAD, stop and ask
  the user which branch to create or check out.
- Record HEAD and any pre-existing dirt before each job, so you can attribute
  every change. A dirty tree does not block submission.
- Anchors and reviews require a clean root. When other files are dirty, list
  them and ask the user to commit or stash them. Leave user changes exactly as
  they are; the user stashes, resets, or commits them.
- Anchor the plan and every phase through
  [references/git-anchors.md](references/git-anchors.md). Phase commits are
  local checkpoints. Consolidation leaves one plan commit.
- Edit coordination files only while no project job is active.
  After submission, do not edit the root until that job is terminal.
  A sub-agent launch counts as a submission.
  During a wave, you may still edit main-checkout `.handover.md`.
- Workers see every file. Keep secrets out of prompts and name secret-bearing
  files as out of scope in the phase prompt.
- Submit sequential jobs one at a time. Verify each result before the next.
  Wave implementation jobs in separate worktrees are the sole exception; see
  [references/waves.md](references/waves.md).

## Setup and Resume

1. Pass the actual Git root, or any directory inside it, as `path` to
   `list(path)`. If unavailable, report it once: planning continues;
   Execute and Review use the [Executor fallback](references/executors.md#fallback).
2. Resolve plan-artifact tracking as described below.
3. Reconcile with `list(path)`, handover `job_refs`, and Git; act on
   the first match:

| Handover | Jobs | Git | Action |
|---|---|---|---|
| Job ref set | That job active | Any | Wait for it. No local edits. |
| Job ref set | That job terminal | Changes present | Read its result and resume at its gate. |
| No pending ref | None active | Clean at last checkpoint | Continue from `next_action`. |
| Any | Active job absent from handover | Any | Stop. Report the job ID and ask. |
| Any other combination | | | Stop. Report all three states and ask. |

### Plan-Artifact Tracking

`refract.plans.tracking` holds `tracked` or `untracked` and decides whether
anything under `docs/plans` is committed. Read and write it with
`git config --local`, so no global or system value leaks across repositories.
It lives in `.git/config`, which is never pushed and survives history rewriting
and `git clean`. Resolve it once per repository and persist it.

Take the first rung that matches. Rung 2 precedes rung 3, so a repository that
commits plans and later ignores the path stays `tracked`:

| Rung | Condition | Mode | Ask |
|---|---|---|---|
| 1 | The key is already set | Its stored value | No |
| 2 | `git ls-files docs/plans` returns rows | `tracked` | No |
| 3 | `git check-ignore -q docs/plans` succeeds | `untracked` | No |
| 4 | Neither signal | The user's answer | Once, then persist |

In `untracked` mode, append `docs/plans/` to `.git/info/exclude` unless rung 3
matched, and warn once that `git clean -fdx` destroys the plan directory and a
fresh checkout starts without it. Leave `.gitignore` to the project; a
committed ignore file imposes one contributor's choice on everyone.

Tracking mode governs plan-artifact checkpoints alone. Anchors and the
clean-root requirement are identical in both modes.

## Gate 1: Plan

1. Confirm scope, acceptance criteria, risks, and fresh verification commands.
2. Split work that one implementation job cannot safely own.

Emit:

```text
# ROUTE
- Executor: external | subagent | inline | hybrid
- Rigor: reviewed | planned | full
- Sequence: worker-implement -> code-review
- Implement Profile: <name | default>
- Review Profile: <name | default>
- Implement Reasoning: <value | default>
- Review Reasoning: <value | default>
- Reason: <one line>
- Done When: <fresh checks>
```

## Gate 2: Execute

For folder plans, `executing-plans` owns the phase-file checkpoint.

1. Submit one prompt-only `worker-implement` job with the saved route, built from
   [implementer-prompt.md](../executing-plans/implementer-prompt.md). Pass
   `Implement Reasoning` as `submit(reasoning=...)`; `default` sends no override. Its
   prompt names the absolute `phase-<NN>/prompt.md` path. Under another
   Executor, run the same prompt per
   [executors.md](references/executors.md#running-jobs).
2. Wait for the terminal result. Answer each `pending_question` from
   the plan or the user.
3. Diff the working tree against the recorded HEAD. Compare it with ERP
   `FILES MODIFIED` and the phase file set. An undeclared or out-of-scope path
   is a specification failure for Gate 3.
4. Act on the ERP `NEXT` line, not on the job state:

| Outcome | Action |
|---|---|
| `TASK_COMPLETE` | Run phase validation. Create a temporary checkpoint commit only after it passes. |
| `BLOCKED` | No checkpoint. Answer each `CLARIFICATIONS NEEDED` item from the plan or the user, then submit one resumed job carrying only the answers. For an escalation item, apply a remedy below instead. |
| `CONTINUE_CONTEXT` | Validate what exists and checkpoint if it passes. Submit one resumed job saying "Continue Phase <NN>". |
| ERP block or `NEXT` missing | Submit one resumed job asking for the ERP response of the current state. |
| Job failed, cancelled, or interrupted | Partial changes remain on disk. Reconcile and report them, then read `failure_kind` and apply [Recovery](references/tool-contract.md#recovery): `submit(from_job=<job id>)` once onto `next_target` if the prompt and file set still hold; otherwise submit a new job. The server already retries, opens a fresh session, and falls back on its own when `replay_safe`, and it resumes once after an eligible transient provider error, as the tool contract describes. |

When a `BLOCKED` item
reports missing context, failed fixes, or a task beyond the worker, take the first
remedy that fits and that did not already fail for the item. Each remedy counts as
one `BLOCKED` round.

1. Give the missing context, path, or ruling in the resumed job. Before a job that
   adds a path, add the path to the phase file set in `PLAN.md` and `prompt.md`, or
   to the job prompt under Rigor `reviewed`.
2. Run the job again on another target or with a higher reasoning level. When the
   blocked job has a complete prompt and `fresh=true`, use `submit(from_job=<job id>)`
   for `next_target`, or this call for the same target:
   `submit(from_job=<job id>, target=<last target>, reasoning=<level>)`.
   Otherwise, reconcile the partial changes and submit a new complete prompt with
   `fresh=true` and another `profile` or a higher `reasoning`. Without `from_job`,
   `submit` does not accept `target`.
3. Split the task in `prompt.md`, or in the job prompt under Rigor `reviewed`, and
   submit the first part. Submit each next part after the previous part returns
   `TASK_COMPLETE`. Run phase validation only after the last part.
4. For a plan defect, rule on the smallest plan change and record the ruling in
   `journal.md`, or in the final report under Rigor `reviewed`. Ask the user when
   the change alters the confirmed design.

Bounds: two `BLOCKED` rounds, two continuations, and one ERP re-request per
phase. Past a bound, or on any unanswerable clarification, set handover
`BLOCKED` and report. A `from_job` submit does not reset the tree. All recovery is your own
Git.

## Gate 3: Review

After the implementation checkpoint, run
[references/review.md](references/review.md): specification review, then
independent quality review, then the bounded review-fix loop. Pass
`Review Reasoning` as `submit(reasoning=...)` for quality review jobs, and
`Implement Reasoning` for `FIX:` jobs; `default` sends no override. Rigor `planned`
skips the quality review, and Rigor `reviewed` uses its own range; see
[references/rigor.md](references/rigor.md).

Derive each status by the first matching rule:

| Findings | Status |
|---|---|
| Any correctness or security finding | `FAIL` |
| Any other blocking finding | `FAIL` |
| Only non-blocking findings, each with a named owner | `PASS_WITH_DEBT` |
| None | `PASS` |

Record debt with its owner in the journal `Review Result` and in handover.

```text
# CODE QUALITY REVIEW
- Status: PASS | PASS_WITH_DEBT | FAIL
- Findings: <severity, path, line, actionable fix>
- Scope checked: <paths>
```

```text
# REVIEW
- Spec Status: PASS | PASS_WITH_DEBT | FAIL
- Quality Status: PASS | PASS_WITH_DEBT | FAIL
- Next: done | debt + owner | retry/clarify
```

## Handover

Read [references/handover.md](references/handover.md) before creating or
editing `.handover.md`. Track plan progress per
[references/progress.md](references/progress.md).

| Status | Meaning | Action |
|---|---|---|
| `ACTIVE` | `next_action` is runnable. | Continue. |
| `BLOCKED` | Waiting on the user. `next_action` names what is needed. | Show `next_action`; continue once the user resolves it. |
| `STALE_ANCHOR` | An anchor failed to resolve. | Stop and report the anchor until the user resolves it. |
| `DONE` | Plan consolidated and verified. | Report completion and stop. |
