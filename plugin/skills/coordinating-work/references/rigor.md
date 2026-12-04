# Rigor

This file owns the Rigor axis: which gates run. `using-refract` selects the
value. [executors.md](executors.md) owns who runs each job.

## Values

| Rigor | Plan files and anchors | Spec check and verification | Quality review | Review-fix loop | Cards |
|---|---|---|---|---|---|
| `quick` | No | `verifying-before-completion` only | No | No | No |
| `reviewed` | No | Yes | One | One cycle | No |
| `planned` | Yes | Yes | No | One cycle, spec findings only | Yes |
| `full` | Yes | Yes | Yes | One cycle | Yes |

`full` is the default and keeps the behavior from before Rigor existed. Rigor
values have no order, so an override names a value. A plan records its Rigor in
handover `rigor`.

## Status without quality review

- `planned`: record Quality as `PASS_WITH_DEBT`, owner `user`, with debt
  "Quality review skipped by rigor". Never record `PASS`.
- `quick`: emit no review block. Report the verification evidence.

## quick

Work in place with your own tools. Write no plan files, anchors, or handover,
and make no commit. `verifying-before-completion` still applies.

## reviewed

1. Record HEAD and any pre-existing dirt before work.
2. Emit the Gate 1 route. Run Gate 2 with a self-contained prompt built from the
   request. No phase files exist.
3. Run the declared checks fresh through `verifying-before-completion`.
4. The review range is the diff from the recorded HEAD plus new untracked files.
   When pre-existing dirt overlaps that range, stop and ask.
5. Run one quality review of that range per [review.md](review.md), then its
   bounded review-fix loop.
6. Make no commit. Report the review block and leave the changes to the user.

Under `external`, every `reviewed` job uses `fresh=true` and omits `session`,
because no slug exists.

## planned and full

Run the folder-plan procedure in `executing-plans`. `planned` skips the
independent quality review in Gate 3. Specification review, verification, and
the review-fix loop for specification findings stay.

## Invalid combinations

| Combination | Handling |
|---|---|
| `quick` with any Executor | Only the implement part applies. `hybrid` becomes its implementer. |
| `planned` with `hybrid` | No Refract review runs. Use the `hybrid` implementer and log one journal line. |
| `reviewed` or `full` with `inline` | Allowed. Quality is at most `PASS_WITH_DEBT` per [executors.md](executors.md#review-independence). |
| `quick` or `reviewed` with `executing-plans` or `executing-plans-autonomously` | Reject. A plan needs `planned` or `full`. |
