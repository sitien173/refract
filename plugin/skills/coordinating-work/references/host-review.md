# Host Review

This file owns the `/code-review` run in a host job. [executors.md](executors.md#fallback) says when
`/code-review` is the reviewer. [review.md](review.md) owns the review gate.

## Workflow

1. Capture the `candidate`. Get `patch_path` from `checkpoint(op="diff")` for the
   [review range](checkpoints.md#review-ranges).
2. Set the phase status to `reviewing` with `board_write op=phase`.
3. Call the Skill tool with `code-review`. The `args` are `--include-nits`, `--max-findings all`, the target text, and the marker
   `[refract-job plan=<slug> phase=<N> role=review]` on its own line, not first and not last:

   ```text
   --include-nits --max-findings all Review only the changes in <patch_path>.
   [refract-job plan=<slug> phase=<N> role=review]
   <rest of the target text>
   ```

4. The hook opens a host job with role `review` and agent name `code-review`, and replaces the marker with its job ID.
   An unmarked call opens no job. The hook denies the call when the job does not open,
   or when the marker is not on its own line.
5. Get the job ID from the phase row `review_job`. Read the board again before the next write.
6. Read the reply with `wait(job_ids)`. The server stores it as the `result` post, so post no copy of it.
7. Capture again, and confirm an empty diff against the reviewed candidate.
8. Triage the findings per [review-findings.md](review-findings.md#triage).

Pass no `--fix`, no `--comment`, no `ultra`, and no effort level. `/code-review` then uses the level that the user
typed last. Without `--max-findings all`, the report can leave out findings. That setting stays after the run: tell the
user once that `/code-review --max-findings default` resets it. Claude Code can ask for read permission, because `patch_path` is outside the project.

## Target text

The target text holds:

- `patch_path`,
- the acceptance criteria and the reviewer checklist,
- the paths in FILES MODIFIED and the phase claims,
- the check results from [review.md](review.md#specification-and-verification),
- the rules of [review-findings.md](review-findings.md#reviewer-prompt), written out in full,
- an order to review no other change and to edit no file.

It holds no implementation conversation and no secret. It quotes no `Refract job ID:` line of another
`/code-review` job, because two different IDs leave the job `running`.

## Report

Accept the report as text or as JSON. Each label of `/code-review` enters triage as follows:

| Label | Triage |
|---|---|
| `important` | `blocking` |
| `nit` | `non-blocking` |
| `pre-existing` or `pre_existing` | Out of scope, per [review-findings.md](review-findings.md#triage) |

A finding with no label takes its severity from the reviewer rules.

## Failures

- When the `code-review` skill is missing, fails, or returns no forked agent, `cancel` a job that is still
  `running`, then use the fallback reviewer of [executors.md](executors.md#fallback).
- When the stored reply is not a finished report, such as "waiting for the finders", use the final report that the
  review agent returns to you, and post it as a `note`. When no final report exists, review again.
- After a session resume, `cancel` a `/code-review` job that is still `running`, confirm that the candidate did not
  change, and review again.
