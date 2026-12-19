<!-- refract-shared-version: 5.0.1 -->
# External Response Protocol (ERP)

Response format for the phase implementer. The coordinator reads each section.

## Response block

Return exactly this block:

```text
# EXTERNAL RESPONSE
## META
- Phase / Started / Finished / Board
## SUMMARY
[one sentence]
## FILES MODIFIED
| Action | Path | Change |
## NOTES
- `note` posts (## Task <M>, …)
## SPEC COMPLIANCE
- Meets Spec? YES | WITH_DEBT | NO: [one line]
## CLARIFICATIONS NEEDED
None, or the exact questions
## NEXT
TASK_COMPLETE | BLOCKED | CONTINUE_CONTEXT
```

- **META:** phase number, ISO start and finish timestamps, and board slug.
- **SUMMARY:** what the phase or fix batch delivered.
- **FILES MODIFIED:** every project file you created or modified. Use project-relative paths.
  Leave out board posts, because they are not project files.
- **NOTES:** the `note` post task blocks and fresh check counts.
- **SPEC COMPLIANCE:** your assessment against the phase `Done When`.
  - `YES`: every acceptance criterion passes, with behavioral RED to GREEN
    evidence and fresh checks.
  - `WITH_DEBT`: every blocking criterion passes; non-blocking follow-ups are
    in `note` posts.
  - `NO`: a required criterion or check is unmet.

## NEXT

| `NEXT` | Requires |
|---|---|
| `TASK_COMPLETE` | `Meets Spec? YES` or `WITH_DEBT`, and `CLARIFICATIONS NEEDED: None`. |
| `BLOCKED` | Questions in `CLARIFICATIONS NEEDED`, or an environment blocker you cannot resolve. |
| `CONTINUE_CONTEXT` | A clean stop to continue in a follow-up turn. |

## Completion line

After the block, emit exactly one status line:

```text
Phase <N> completed. Journal posted to board <slug>.
Phase <N> blocked. Journal posted to board <slug>.
Phase <N> continuing. Journal posted to board <slug>.
```

Use `completed` only with `TASK_COMPLETE`, `blocked` only with `BLOCKED`, and
`continuing` only with `CONTINUE_CONTEXT`. When the journal post failed, or you
work without the board, write `Journal in reply.` in place of the journal clause.
