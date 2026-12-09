# Review Findings

This file owns the rules that every `code-review` prompt carries and the triage
of review findings before a fix batch. [review.md](review.md) owns when reviews
and fix batches run.

## Reviewer prompt

Add these rules to every `code-review` prompt:

- Give each finding one severity. `blocking` is a correctness, security, or
  data-loss defect, an unmet acceptance criterion, or a change outside the
  allowed paths. `non-blocking` is a real defect or debt that does not stop
  the phase. Each finding names the path, the line, the evidence, and an
  actionable fix.
- Treat the ERP response, `notes.md`, and `journal.md` as claims to check against the diff
  and the check results. A claim of a passing check is not evidence unless the
  check results in the prompt show it.
- Report every finding in the review range, also a finding that the plan seems
  to allow. Mark such a finding `plan conflict` and quote the plan text.

Do not tell the reviewer which findings to skip, which risks you accept, or
which result you expect. Give the plan text and the check results, and let the
reviewer judge them.

## Triage

Triage the findings of every review, also a re-review and a review with only
non-blocking findings. Check each finding against the reviewed code: the
checkpoint commit, or the working tree and new untracked files under Rigor
`reviewed`. Act on the first matching rule:

| Finding | Action |
|---|---|
| The cited code does not show the defect, or the evidence is wrong | Reject it. Record the evidence: a path and line, a command output, or plan text. |
| The finding conflicts with the plan text, or the reviewer marked it `plan conflict` | Rule on it with the plan text as the authority, and record the ruling. Then accept or reject the finding as the ruling decides. Under Rigor `reviewed`, the user request is the plan text. When the ruling changes the confirmed design, ask the user first. |
| You cannot decide it from the code, the plan, or the check results | Ask the user before any `FIX:` job. |
| Any other finding | Accept it with its severity. |

Under `executing-plans-autonomously`, decide each item that this table sends
to the user, and log the decision per that skill.

Never drop a finding silently. Each finding ends as accepted or rejected.
Record each result and its reason in `journal.md` under `## Review Result`.
Rigor `reviewed` has no `journal.md`, so list each result in the final report.

Derive the Gate 3 status only after every finding ends. Only accepted
`blocking` findings enter the fix batch. Accepted `non-blocking` findings
become debt with a named owner per Gate 3. Rejected findings do not count
toward the Gate 3 status. Report their count with the `# REVIEW` block.
