# Executors

This file owns the Executor axis: who runs implement, review, and adviser
work. [rigor.md](rigor.md) owns which gates run. The Refract job rules in
[tool-contract.md](tool-contract.md) apply only to Refract jobs.

## Values

| Executor | Implement | Review | Adviser |
|---|---|---|---|
| `external` | `worker-implement` job through Refract | `code-review` job through Refract | `adviser` job through Refract |
| `subagent` | A host sub-agent | A new read-only host sub-agent | A new read-only host sub-agent |
| `inline` | The Coordinator | The Coordinator | The Coordinator |
| `hybrid` | A host sub-agent, or the Coordinator when the host has none | `code-review` job through Refract | `adviser` job through Refract |

`external` is the default and keeps the behavior from before Executors existed.

## Selection

Take the first value that exists:

1. An override in the request, such as `--executor subagent`.
2. `executor` in the plan's `.handover.md`.
3. `git config --local refract.executor`.
4. `external`.

Under Rigor `quick`, use `inline` unless the request overrides it. Reject an
unknown value and list the four values.

A plan override is written to handover `executor`, and the phase report records
the change. Later resumes reuse it. The override applies from the next job. An
active Refract job must be terminal or cancelled first.

## Fallback

An Executor is unavailable when it needs Refract and `list(path)` fails, or
when it needs a sub-agent and the host has no sub-agent tool. Propose the next
Executor in the order `external` -> `subagent` -> `inline`. `hybrid` falls
back to `subagent`.

- `executing-plans` and other interactive skills ask the user once, then
  continue with the answer.
- `executing-plans-autonomously` switches without asking and logs the decision
  in `.handover.md`.

Planning continues while an Executor is unavailable.

## Running jobs

**`external`.** Follow [tool-contract.md](tool-contract.md) and the Coordinator
gates unchanged.

**`subagent`.**

- Launch the host's sub-agent tool with the self-contained prompt that a
  Refract job would get: `implementer-prompt.md` and the bundled worker
  contract for implement, the reviewer contract in [review.md](review.md) for
  review.
- Tell a review or adviser sub-agent that it is read-only. Give a review
  sub-agent only the diff range, FILES MODIFIED, criteria, and check results,
  never the implementation conversation.
- Keep secrets out of the prompt, as for a Refract job.
- A sub-agent has no `pending_question`. It asks through ERP `BLOCKED`, and the
  Gate 2 bounds apply.
- When a sub-agent fails or returns unusable output, inspect its local effects,
  then launch one new sub-agent once. After that, report the failure.
- Record the sub-agent ID in `job_refs`, or `subagent` when the host returns
  no ID.

**`inline`.** Edit the files yourself. Write `notes.md` and the journal
`## Implementation Response` from the ERP template, then run the same checks.
The Gate 2 diff, scope, and checkpoint rules apply unchanged.

**`hybrid`.** Implement as `subagent`, or as `inline` when the host has no
sub-agent tool. Record the actual implementer in the journal. Review and consult
as `external`.

A sub-agent launch counts as a submission for the source freeze.

## Review independence

| Reviewer | Highest Quality status |
|---|---|
| Refract `code-review` job | `PASS` |
| Refract `code-review` job on the implementer's backend and model | `PASS_WITH_DEBT`, debt "Quality reviewed by the implementer's model", owner `user` |
| New sub-agent without the implementation context | `PASS` |
| The Coordinator under `inline` | `PASS_WITH_DEBT`, debt "Quality self-reviewed", owner `user` |

## Resume

| Executor | Reconcile from |
|---|---|
| `external` | The Coordinator resume table |
| `subagent`, `inline` | Git, `journal.md`, and handover. A recorded sub-agent job ref counts as terminal, because a sub-agent does not outlive its session. |
| `hybrid` | Git and `journal.md` for implement, the resume table for Refract review jobs |

## Waves

| Executor | Wave behavior |
|---|---|
| `external` | [waves.md](waves.md) unchanged |
| `subagent` | Create worktrees and branches through [waves.md](waves.md). Launch one sub-agent per worktree with that worktree as its code root. Skip the round-robin `timeout_s=60` wait, because the host reports completion. |
| `inline` | Run the wave phases sequentially in the main checkout. Create no worktree. |
| `hybrid` | Implement as `subagent`. Integrate and review serially through Refract per [waves.md](waves.md). |

## Cards

Card calls are Refract tools. Make them under Rigor `planned` and `full` while
`list(path)` works, and link only Refract job IDs in `job_ids`. When Refract is
unavailable for the run, skip the board for the whole run. Write one journal
line and one handover `debt` entry instead of one per failed call.
