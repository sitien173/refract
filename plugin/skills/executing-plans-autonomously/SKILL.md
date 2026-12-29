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
defer. You make every decision yourself and record it. Run from the current
phase through consolidation in one pass, emitting each phase report and continuing.
Never set the board or a phase `BLOCKED` and never pause for the user, except at
a hard stop. Where another skill or reference says to ask the user or to set
`BLOCKED`, take the decision in this table instead.

| Stop point | Decision |
|---|---|
| Worker `BLOCKED` or `pending_question` | Answer from the plan, design, and code. When they give no answer, choose the option that keeps the confirmed design and is easiest to undo. |
| Board `BLOCKED` on resume | Set it `ACTIVE` and continue from `next_action`. |
| Gate 2 bound reached | Take the next remedy that did not fail: another target or a higher reasoning level, a split, then implement the phase yourself. When the strategy reviews it, add debt "Quality self-reviewed", owner `user`. Under `plan`, the whole-plan review also covers this phase. |
| Plan defect | Make the smallest plan change that keeps the confirmed design. Update `PLAN.md`, the board phase, and the claims. |
| Test, lint, review, or audit failure | Fix the root cause in code or tests, re-verify, and re-review where the review-fix loop requires it. |
| Findings remaining after the review-fix loop | Run one more fix cycle. For a blocking finding still open after it, fix it yourself and re-verify. Record each finding that stays open as debt, owner `user`, and set Quality `FAIL`. |
| Live or smoke check hits an environment limit, mock discrepancy, or nondeterminism | Investigate. When it cannot be resolved within the repository's constraints, such as read-only checkouts or secret handling, defer it with the exact finding. |
| `PASS_WITH_DEBT` or deferred scope awaiting sign-off | Accept it with a named owner. |
| Executor unavailable | Switch to the other Executor per [executors.md](../coordinating-work/references/executors.md#fallback). |
| Daemon down | Start `refract serve` once as a background process, confirm `refract status`, and resume. |
| Changed path outside every claim | When a job's ERP `FILES MODIFIED` lists it, add it to the phase claims under the claim rule, or restore it to the phase `base` when the phase does not need it. Otherwise it is a user edit: leave it, and keep it out of every review range and the end commit. |
| Restore refused because a path changed | Keep the current files and continue. The next job starts from them. |
| Restore of a failed wave phase | Restore it per [waves.md](../coordinating-work/references/waves.md#failed-wave-phase) without asking. |
| A phase still fails after every remedy | Record the failing evidence as debt, set the phase `requeued` with a `summary` that names the failure, skip its dependent phases, and finish the other phases. |
| End commit question at consolidation | Make the commit when `PLAN.md` names a message. Leave each `base_dirty` path out of it, and skip the commit when no path remains. |

## Decision Record

Record each decision when you make it: one `decision` post with the stop point,
the finding, the options, the choice, and the reason. Name it in the phase
`summary` that `board_write op=phase` sets, and add each deferral with
`board_write op=debt_add` and an owner. The final report lists each decision.

## Hard Stops

Stop only when no decision is safe. Set the board `BLOCKED`, write the exact
question in `next_action`, and report:

- The daemon does not start, so the board and the checkpoints are unreachable.
- The next step needs a secret, a credential, a login, or a paid or external
  action that the plan does not name.
- Every option overwrites or deletes user work that no checkpoint holds.

After the user resolves the stop, invoking this skill again resumes from the
current phase.

## Workflow

1. **Resolve target.** Use the named plan path or `<plan-slug>`, or the single
   `ACTIVE` board from `board_read(path)`. Read `PLAN.md`, `DESIGN.md` if present,
   the board state, and existing `read_first` paths. An `--executor <value>`
   argument, `hybrid` or `external`, overrides the Executor per
   [executors.md](../coordinating-work/references/executors.md#selection).
2. **Reconcile.** Run Coordinator setup and job reconciliation. Resolve a
   `BLOCKED` board under the policy and continue from the current
   unfinished phase.
3. **Run waves.** Loop waves until every phase has its `accepted` checkpoint or the policy recorded it as failed, selecting
   each per [waves.md](../coordinating-work/references/waves.md).
   A single-phase wave runs the `executing-plans` phase steps unchanged; a
   multi-phase wave runs through `waves.md`. The [review strategy](../coordinating-work/references/review-strategies.md)
   selects the quality reviews. When a wave phase fails,
   set it `requeued` and record a `decision` post instead of blocking.
   Track plan progress per
   [progress.md](../coordinating-work/references/progress.md).
4. **Final audit.** After the final phase closes, check every plan acceptance
   criterion and run the [final checks](../coordinating-work/references/checkpoints.md#final-checks).
   Fix regressions; log unresolvable environment items as debt.
5. **Consolidate** through the sole
   [consolidation procedure](../coordinating-work/references/checkpoints.md#consolidation).
   It owns the `DONE` status, the optional end commit, and final verification.
   When the policy recorded a failed phase, skip consolidation and leave the board `ACTIVE` naming that phase.
   Do the same when the whole-plan Quality is `FAIL`, and name its open findings.
6. **Report.** End with the final report and a decision log: one line for each
   `decision` post, with its post ID, stop point, and choice.
