# Rigor

This file owns the Rigor axis: which gates run. `using-refract` selects the
value. [executors.md](executors.md) owns who runs each job.

## Values

| Rigor | Plan files and board | Spec check and verification | Quality review | Review-fix loop |
|---|---|---|---|---|
| `quick` | No | `verifying-before-completion` only | No | No |
| `reviewed` | A board without phases | Yes | One | One cycle |
| `planned` | Yes | Yes | No | One cycle, spec findings only |
| `full` | Yes | Yes | Yes | One cycle |

`full` is the default and keeps the behavior from before Rigor existed. Rigor
values have no order, so an override names a value. A plan records its Rigor in
the board `rigor`.

## Status without quality review

- `planned`: record Quality as `PASS_WITH_DEBT`, owner `user`, with debt
  "Quality review skipped by rigor". Never record `PASS`.
- `quick`: emit no review block. Report the verification evidence.

## quick

Work in place with your own tools. Write no plan files, board, or checkpoints,
and make no commit. `verifying-before-completion` still applies.

## reviewed

1. Create a board with a new kebab-case slug and no phases. Capture `base`
   before work. Earlier changes stay in `base`, so they do not block work.
2. Emit the Gate 1 route. Run Gate 2 with a self-contained prompt built from the
   request. No plan files exist.
3. Run the declared checks fresh through `verifying-before-completion`.
4. Capture a `candidate`. The review range is the diff from `base` to that
   candidate, per [checkpoints.md](checkpoints.md#review-ranges).
5. Run one quality review of that range per [review.md](review.md), then its
   bounded review-fix loop.
6. Make no commit. Report the review block, set the board `DONE`, and leave
   the changes to the user.

Under `external`, every `reviewed` job uses `fresh=true` and omits `session`
and `phase`, because the board has no phases.

## planned and full

Run the folder-plan procedure in `executing-plans`. `planned` skips the
independent quality review in Gate 3. Specification review, verification, and
the review-fix loop for specification findings stay.

## Invalid combinations

| Combination | Handling |
|---|---|
| `quick` with any Executor | Only the implement part applies. `hybrid` becomes its implementer. |
| `planned` with `hybrid` | No Refract review runs. Use the `hybrid` implementer and record the skipped review in a `review` post. |
| `reviewed` with `subagent` or `hybrid` | The board has no phase to bind, so open no host job. Launch the sub-agent with the full request in the prompt. It returns its notes and ERP block in its reply. |
| `reviewed` or `full` with `inline` | Allowed. Quality is at most `PASS_WITH_DEBT` per [executors.md](executors.md#review-independence). |
| `quick` or `reviewed` with `executing-plans` or `executing-plans-autonomously` | Reject. A plan needs `planned` or `full`. |
