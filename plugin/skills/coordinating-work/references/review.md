# Gate 3 Review Procedure

Executors other than `external` run these jobs per [executors.md](executors.md). Rigor `planned` skips the
independent quality review, and Rigor `reviewed` uses the range in [rigor.md](rigor.md).

## Specification and verification

After implementation is terminal and the validated changes have a checkpoint:

1. Require no active project job and a clean root.
2. Inspect `refs/plans/<slug>/phase-<NN>/base..HEAD`. Resolve the anchor through
   [git-anchors.md](git-anchors.md). A stale anchor halts here.
3. Check declared paths and acceptance criteria.
4. Apply `verifying-before-completion` to run every declared command fresh.
   Keep each command, exit status, counts, and failing lines for the reviewer.
5. Recheck the same HEAD and clean state.

Any scope, requirement, or evidence failure blocks quality review and enters the review-fix loop as blocking findings.

## Independent quality review

Review only what this phase changed. Submit the first `code-review` job for a plan with `fresh=true` and a full
reviewer contract. Submit later review jobs prompt-only, scoped to the phase delta with:

- the exact range `refs/plans/<slug>/phase-<NN>/base..HEAD`,
- paths in FILES MODIFIED,
- acceptance criteria and reviewer checklist,
- the selected profile and plan `session`,
- an instruction to post steps with `refract update-steps`; a failed call never stops the review.

Pass `review_of` with the phase implement job ID and the ID of every `FIX:` job of the phase. Omit job IDs
that do not exist, such as an implement step run as a sub-agent or inline, and omit `review_of` when no job
ID remains. On `agent_unrouted` whose message names `review_of`, submit the review without `review_of` and
cap Quality at `PASS_WITH_DEBT` with debt "Quality reviewed by the implementer's model", owner `user`. For
any other `agent_unrouted`, follow [tool-contract.md](tool-contract.md) and do not cap Quality.

Instruct the reviewer to judge only whether those changes are correct, secure,
and meet the plan. Pre-existing code outside the delta is out of scope. Add the
reviewer rules from [review-findings.md](review-findings.md).

Pass the step 4 check results in the prompt. The reviewer judges from the diff
and those results, runs a targeted test only to reproduce a suspected blocking
finding, and opens its response with the `# CODE QUALITY REVIEW` block from
Gate 3.

Review through a read-only target, confirm the root is unchanged afterwards, and make no commit for review output.
During a wave, the root-unchanged check excludes main-checkout `.handover.md`; see [waves.md](waves.md).

## Review-fix loop

Triage the findings of every review per [review-findings.md](review-findings.md#triage). When triage
accepts a blocking finding:

1. Collect every accepted blocking finding into one fix batch.
2. Submit one `FIX:` `worker-implement` job on the plan `session`, listing only the findings, allowed paths,
   the tests for the findings as affected checks, and the absolute path of `<plugin-root>/shared/worker-contract.md`.
   Add any build whose output the fix must commit as the last step, and allow its output paths.
3. Run the affected checks fresh and create a temporary checkpoint commit.
4. Read the fix delta against each finding and act on the first matching rule:

| Finding or fix | Action |
|---|---|
| The finding concerns security, data loss, migration, concurrency, authentication, or a public interface | Re-review the fix delta. |
| The fix changes code beyond what the finding names | Re-review the fix delta. |
| Any other fix that addresses its finding, such as a local logic fix with a regression test, a rename, documentation, style, or a test-only change | Close the finding and record the decision in `journal.md`. |

5. Exit when no blocking findings remain.

A re-review passes `review_of` with the implement job ID and every `FIX:` job ID, omitting missing IDs and
falling back only on `agent_unrouted` whose message names `review_of`. Bound this to one automatic fix cycle.
When triage accepts a blocking finding from the re-review, set handover `BLOCKED` and return the findings to the user.

## Unusable output

When a `succeeded` job returns output the review cannot use, inspect its
partial local effects first. Then follow Recovery in
[tool-contract.md](tool-contract.md#recovery): call `submit(from_job=<job id>)` for the
next target, or `submit(from_job=<job id>, target=X)` to pin one. The server
already retries and falls back on its own when `replay_safe`. Require ERP only where the
workflow requires it.

## Finalize phase

After both reviews pass and no job is active:

1. When a fix cycle ran, run every declared command fresh once. Append
   evidence to `journal.md`.
2. Checkpoint final coordination state under `tracked`.
3. Set `refs/plans/<slug>/phase-<NN>/impl` to the current HEAD.
4. Update `.handover.md` with both phase refs and summaries.
5. Confirm the root is clean.

The phase checkpoint is temporary branch history. Its refs remain authoritative
after final plan consolidation.

## Finalize plan

After the final phase closes, follow the sole
[consolidation procedure](git-anchors.md#consolidation). That procedure owns
final coordination state, the replacement commit, and final verification.
