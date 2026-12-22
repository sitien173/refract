---
name: executing-plans
description: "Use when the user asks to run, continue, or resume a plan or its next phase, even without naming the plan. Without a plan, use `writing-plans` first."
compatibility: Execute and Review require a running Refract server. Git is optional.
---

# Executing Plans

## Role

This skill owns the folder-plan phase procedure. Load
`coordinating-work` first.

## Constraints

- Run only Rigor `planned` or `full`. Reject `quick` and `reviewed`, because
  they have no plan.
- Execute folder-layout plans only, one wave per invocation. Send a flat plan
  back through `writing-plans` for conversion.
- A plan folder with `.handover.md` and no board uses the old format. Report that it is not supported, leave it as archive, and offer `writing-plans`.
- Ask about missing scope or conflicting state; leave files as they are.

## Workflow

1. **Resolve target.** A path or slug argument names the plan. A number names
   the phase. With no argument, use the single `ACTIVE` board from `board_read(path)`.
   With zero or several candidates, list them and ask. An `--executor <value>`
   argument overrides the Executor per
   [executors.md](../coordinating-work/references/executors.md#selection). Then select the next
   wave from `Depends on:` lines and phase `accepted` checkpoints per [waves.md](../coordinating-work/references/waves.md).
   A single-phase wave runs steps 2 to 10 unchanged. A multi-phase wave runs
   through `waves.md`, emits one phase report per phase, and
   sets `BLOCKED` for a failed wave phase after the other phases close.
   When the board `parallel` key is `workspaces`, skip wave selection: one invocation
   runs every phase through [workspaces.md](../coordinating-work/references/workspaces.md),
   emits one phase report per phase, and sets `BLOCKED` for a failed phase after the other phases close.
2. **Check status.** Act on the board `status` per the Coordinator's Board
   table. A requested phase other than `current_phase` needs user
   confirmation.
3. **Read** `PLAN.md`, the board state, and the `read_first` paths that exist.
   Confirm the phase scope, its checks, and the plan `**Commit:**` line.
4. **Reconcile.** When a phase row names a job, apply the Coordinator's resume
   table before any edit.
5. **Routes.** Do not call `list` for routes during an active phase; reuse
   its saved routes. For a new phase, run Coordinator setup and call `list`
   once.
6. **Prepare.** Require the plan `base` checkpoint. When it is missing, set the
   board `BLOCKED` and stop. Post the phase request as a `prompt` post built
   from `worker-prompt.md`, and set the phase claims from its `Files` with
   `board_write op=claims`. Write the phase `checklist` per
   [board.md](../coordinating-work/references/board.md#checklist) and keep it
   current through steps 8 and 9. Track plan progress per
   [progress.md](../coordinating-work/references/progress.md).
7. **Capture.** Capture the phase `base` checkpoint and record it on the phase
   row. See [checkpoints.md](../coordinating-work/references/checkpoints.md).
8. **Execute and review.** Emit the Gate 1 route, run Gate 2 with
   `worker-prompt.md`, then Gate 3 with its bounded review-fix loop.
9. **Finalize phase** per
    [review.md](../coordinating-work/references/review.md#finalize-phase). Set the board
    `current_phase` and `next_action` to the next phase, emit the phase report
    from the phase journal view, and stop after the last phase of the wave.
10. **Finalize plan** after the final phase using the sole
    [consolidation procedure](../coordinating-work/references/checkpoints.md#consolidation).

## Gotchas

- A phase you implement yourself, for example after the user cancels its job,
  has no independent review. Record Quality as open debt, never as `PASS`.
- A phase that routes no worker still gets its `prompt` and `note` posts, and
  an ERP `result` post. Without them, closeout rebuilds follow-ups from memory.
  A sub-agent phase gets them from its host job: post no copy.

## Output Format

```text
# PHASE REPORT
- Plan: docs/plans/<slug>
- Phase: <N> <outcome> - DONE | BLOCKED | FAILED
- Checkpoint: <phase accepted checkpoint ID> | none
- Checks: <command> -> <result>
- Review: Spec <status>, Quality <status>
- Debt: <item and owner> | none
- Next: <next_action>
```
