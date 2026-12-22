---
name: executing-plans-autonomously
description: "Use when the user asks to execute an entire plan autonomously, through every phase, final audit, and consolidation, without pausing for permission."
compatibility: Execute and Review require a running Refract server. Git is optional.
---

# Executing Plans Autonomously

## Role

This skill owns the no-pause policy for a full plan run. Load
`coordinating-work` and `executing-plans` first. Run their
procedures unchanged, except that every point where they stop for the user
becomes a logged decision under the policy below.

## Decision Policy

Treat this skill's invocation as maintainer authorization to decide, fix, and
defer. Run from the current phase through consolidation in one pass, emitting
each phase report and continuing. Stop for the user only at a hard stop.

| Stop point | Decision |
|---|---|
| Worker `BLOCKED`, `pending_question`, or board `BLOCKED` | Answer from the plan, design, and code. Set the board `ACTIVE` and continue. |
| Test, lint, review, or audit failure | Fix the root cause in code or tests, re-verify, and re-review where the review-fix loop requires it. |
| Findings remaining after the review-fix loop | Run one more fix cycle under the same re-review rule. |
| Live or smoke check hits an environment limit, mock discrepancy, or nondeterminism | Investigate. When it cannot be resolved within the repository's constraints, such as read-only checkouts or secret handling, defer it with the exact finding. |
| `PASS_WITH_DEBT` or deferred scope awaiting sign-off | Accept it with a named owner. |
| Executor unavailable | Switch to the next Executor per [executors.md](../coordinating-work/references/executors.md#fallback). |
| Restore of a failed wave phase | Restore it per [waves.md](../coordinating-work/references/waves.md#failed-wave-phase) without asking. |
| End commit question at consolidation | Make the commit when `PLAN.md` names a message and no staged path is in `base_dirty`. |

Log every decision with its finding and rationale in a `decision` post and in
the phase `summary` that `board_write op=phase` sets. Record each deferral with
`board_write op=debt_add` and an owner.

## Hard Stops

These protect the user's work, so the run stops and reports instead of deciding:

- The daemon is down, so the board and the checkpoints are unreachable.
- A changed path outside every claim, because it can be a user edit.
- A restore that the server refuses because a path changed.
- An end-commit path in `base_dirty`, because it holds changes from before the plan.
- Blocking findings still open after the second fix cycle.

After the user resolves the stop, invoking this skill again resumes from the
current phase.

## Workflow

1. **Resolve target.** Use the named plan path or `<plan-slug>`, or the single
   `ACTIVE` board from `board_read(path)`. Read `PLAN.md`, `DESIGN.md` if present,
   the board state, and existing `read_first` paths. An `--executor <value>`
   argument overrides the Executor. Reject Rigor `quick` and `reviewed`.
2. **Reconcile.** Run Coordinator setup and job reconciliation. Resolve a
   `BLOCKED` board under the policy and continue from the current
   unfinished phase.
3. **Run waves.** Loop waves until every phase has its `accepted` checkpoint, selecting
   each per [waves.md](../coordinating-work/references/waves.md).
   A single-phase wave runs the `executing-plans` phase steps unchanged; a
   multi-phase wave runs through `waves.md`. When a wave phase fails,
   set it `requeued` and record a `decision` post instead of blocking.
   When the board `parallel` key is `workspaces`, run the whole plan through
   [workspaces.md](../coordinating-work/references/workspaces.md) instead of waves; a failed phase follows its
   Errors table, with a `decision` post.
   Track plan progress per
   [progress.md](../coordinating-work/references/progress.md).
4. **Final audit.** After the final phase closes, check every plan acceptance
   criterion and run every verification command on the current files. Fix
   regressions; log unresolvable environment items as debt.
5. **Consolidate** through the sole
   [consolidation procedure](../coordinating-work/references/checkpoints.md#consolidation).
   It owns the `DONE` status, the optional end commit, and final verification.
