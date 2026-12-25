<!-- refract-shared-version: 5.0.8 -->
# External Response Protocol (ERP)

Response format for the phase worker. Your final reply is this block. The
server stores the reply of a board job as the `result` post of the job, and the
Coordinator reads each field.

## Response block

Return exactly this block:

```text
# EXTERNAL RESPONSE
NEXT: TASK_COMPLETE | BLOCKED | CONTINUE_CONTEXT
SPEC: YES | WITH_DEBT | NO - <one line>
SUMMARY: <one sentence>
NOTES: <post IDs | none>
CLARIFICATIONS: none | <questions>
## FILES MODIFIED
| Action | Path | Change |
```

- **NEXT:** one value from the table below.
- **SPEC:** your assessment against the phase `Done When`.
  - `YES`: every acceptance criterion passes, with behavioral RED to GREEN
    evidence and fresh checks.
  - `WITH_DEBT`: every blocking criterion passes; non-blocking follow-ups are
    in `note` posts.
  - `NO`: a required criterion or check is unmet.
- **SUMMARY:** what the phase or fix batch delivered.
- **NOTES:** the IDs that `refract board post --kind note` printed, or `none`.
  Without a board, put the `note` blocks above the ERP block in your reply and
  write `none`.
- **CLARIFICATIONS:** `none`, or the exact questions.
- **FILES MODIFIED:** every project file you created or modified. Use project-relative paths.
  Leave out board posts, because they are not project files.

## NEXT

| `NEXT` | Requires |
|---|---|
| `TASK_COMPLETE` | `SPEC: YES` or `WITH_DEBT`, and `CLARIFICATIONS: none`. |
| `BLOCKED` | Questions in `CLARIFICATIONS`, or an environment blocker you cannot resolve. |
| `CONTINUE_CONTEXT` | A clean stop to continue in a follow-up turn. |
| `WAITING phase:<N>` | Workspace plans only. A dependency phase N has no handoff to pull yet. Use `SPEC: NO - waiting for phase <N>` and `CLARIFICATIONS: none`. List the files that you changed so far. The Coordinator resumes the job after phase N publishes a handoff. |

In a workspace plan, write the value as `NEXT: WAITING phase:<N>` on the `NEXT` line. It is
no failure and no `BLOCKED` round.

The block has no completion line. End the reply with the block.
