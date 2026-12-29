# Review Strategies

This file owns the review strategy: which phases get a quality review, and over which range. The board state key
`quality_review` holds it. [board.md](board.md#field-rules) reads old values. Specification review and worker checks
run for each phase under every strategy.

## Strategies

| Value | Reviewed phases | Review range | Quality status | Failure result |
|---|---|---|---|---|
| `phase` (default) | Each phase | Phase `base` to `candidate` | `PASS`, `PASS_WITH_DEBT`, or `FAIL` on each phase | [Failed review](#failed-review) |
| `big` | Phases with `**Scope:** big` in `PLAN.md` | Phase `base` to `candidate` | As `phase` on a big phase, else empty | [Failed review](#failed-review) |
| `plan` | The last open phase, for the whole plan | Plan `base` to the last `candidate` | One status on the last open phase, else empty | [Failed review](#failed-review) |
| `off` | None | None | `PASS_WITH_DEBT` per [review.md](review.md#disabled-quality-review) | Specification findings only |

Under `big`, a phase with no `Scope` line counts as big.

## Skipped phase

A phase that `big` or `plan` skips has an empty `quality_status`, no debt, and a `summary` that names the strategy.
It closes after specification review and the worker checks, and its dependent phases do not wait for a quality review.

## Whole-plan review

Under `plan`, each earlier phase gets its `accepted` checkpoint after specification review and the worker checks.

Before a phase closes, check whether another phase can still run. If none can, this phase is the last open phase.
It stays `reviewing` until the whole-plan review and its review-fix loop end. In a multi-phase wave, the highest phase
number closes last. When the last open phase fails, no whole-plan review runs, and the plan does not reach `DONE`.
The review runs when that phase runs again.

When the Coordinator implemented any phase of the plan itself, the whole-plan Quality is at most `PASS_WITH_DEBT`,
with debt "Quality self-reviewed", owner `user`.

1. Set the board `next_action` to "Whole-plan review on Phase <N>", so that a resumed session finds the review.
2. Run the reviewer of [executors.md](executors.md#fallback) with `phase=<N>`. The review range is
   from plan `base` to its last `candidate`, with `paths` limited to the `Files` of all phases.
3. Give it the acceptance criteria, check results, and FILES MODIFIED of all phases.
4. For a `review` job, pass in `review_of` one job ID for each distinct backend and model of the implement and `FIX:`
   jobs. `review_of` takes at most 16 IDs. Read the jobs of each phase with `board_read(view="journal", phase=<N>)`.
5. Triage and fix per [review.md](review.md#review-fix-loop), with one `FIX:` job on this phase. Before the job, add
   the paths of the accepted findings to the claims of this phase. After the job, run again the worker checks of each
   phase that owns a changed path.
6. Set `quality_status` on this phase, then finalize it.

## Failed review

A blocking finding that stays open after the fix cycle of [review.md](review.md#review-fix-loop) makes Quality `FAIL`.
Interactive skills set the board `BLOCKED`. `executing-plans-autonomously` follows its Decision Policy.
While the whole-plan Quality is `FAIL`, the plan does not reach `DONE`. A failed whole-plan review restores no files,
also in a multi-phase wave, because the claims then hold paths of accepted phases.
