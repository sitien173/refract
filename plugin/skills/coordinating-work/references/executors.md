# Executors

This file owns the Executor axis: who runs implement, review, and advise
work. [rigor.md](rigor.md) owns which gates run. The Refract job rules in
[tool-contract.md](tool-contract.md) apply only to Refract jobs.

## Values

| Executor | Implement | Review | Adviser |
|---|---|---|---|
| `external` | `impl` job through Refract | `review` job through Refract | `advise` job through Refract |
| `subagent` | `refract:implementer` | New read-only `refract:reviewer` | New read-only `refract:reviewer` |
| `inline` | The Coordinator | The Coordinator | The Coordinator |
| `hybrid` | `refract:implementer`, or the Coordinator when the host has none | `review` job through Refract | `advise` job through Refract |

`external` is the default and keeps the behavior from before Executors existed.

Every Executor needs the Refract daemon for Execute and Review, because the
board and the checkpoints live there. Only Refract jobs can read and post on
the board. Under `subagent` and `inline`, the Coordinator posts the records
for the worker.

## Selection

Take the first value that exists:

1. An override in the request, such as `--executor subagent`.
2. `executor` in the board state.
3. `external`.

Under Rigor `quick`, use `inline` unless the request overrides it. Reject an
unknown value and list the four values.

A plan override is written to the board `executor`, and the phase report
records the change. Later resumes reuse it. The override applies from the next
job. An active Refract job must be terminal or cancelled first.

## Fallback

An Executor is unavailable when it needs a Refract worker and no listed profile
maps its agent, or when it needs a sub-agent and the host has no sub-agent
tool. Propose the next Executor in the order `external` -> `subagent` ->
`inline`. `hybrid` falls back to `subagent`. When the daemon is down, no
Executor helps: stop Execute and Review and report "Start `refract serve`".

- `executing-plans` and other interactive skills ask the user once, then
  continue with the answer.
- `executing-plans-autonomously` switches without asking and records the
  decision in a `decision` post.

Planning continues while an Executor is unavailable.

## Running jobs

**`external`.** Follow [tool-contract.md](tool-contract.md) and the Coordinator
gates unchanged.

**`subagent`.**

- Launch `refract:implementer` for implement work and `refract:reviewer` for
  review or advise work. When the plugin agent is unavailable, launch a general
  sub-agent with the same prompt and tell review or advise sub-agents to work
  read-only.
- Give the agent the self-contained prompt that a Refract job would get, with
  the full phase request in place of the `refract board prompt` step:
  `implementer-prompt.md` and the bundled worker contract for implement, the
  reviewer contract in [review.md](review.md) for review.
- Tell a review or advise sub-agent that it is read-only. Give a review
  sub-agent only the `patch_path`, FILES MODIFIED, criteria, and check results,
  never the implementation conversation.
- Keep secrets out of the prompt, as for a Refract job.
- A sub-agent has no `pending_question` and no board access. It asks through
  ERP `BLOCKED`, and the Gate 2 bounds apply. Post its notes as `note` posts
  and its ERP block as a `journal` post.
- When a sub-agent fails or returns unusable output, inspect its local effects
  with a `candidate` capture, then launch one new sub-agent once. After that,
  report the failure.
- Record the sub-agent ID on the phase row, or `subagent` when the host returns
  no ID.

**`inline`.** Edit the files yourself. Post your notes as `note` posts and the
ERP block as a `journal` post, then run the same checks. The Gate 2 capture,
diff, and claim rules apply unchanged.

**`hybrid`.** Implement as `subagent`, or as `inline` when the host has no
sub-agent tool. Record the actual implementer in the `journal` post. Review and
consult as `external`.

A sub-agent launch counts as a submission for the source freeze.

## Review independence

| Reviewer | Highest Quality status |
|---|---|
| Refract `review` job | `PASS` |
| Refract `review` job on the implementer's backend and model | `PASS_WITH_DEBT`, debt "Quality reviewed by the implementer's model", owner `user` |
| New sub-agent without the implementation context | `PASS` |
| The Coordinator under `inline` | `PASS_WITH_DEBT`, debt "Quality self-reviewed", owner `user` |

## Resume

| Executor | Reconcile from |
|---|---|
| `external` | The Coordinator resume table |
| `subagent`, `inline` | The board posts and the checkpoints. A recorded sub-agent job counts as terminal, because a sub-agent does not outlive its session. |
| `hybrid` | The board posts for implement, the resume table for Refract review jobs |

## Waves

| Executor | Wave behavior |
|---|---|
| `external` | [waves.md](waves.md) unchanged |
| `subagent` | Launch one sub-agent for each wave phase on the project directory, with its claims and the wave worker rules in the prompt. Skip the round-robin `timeout_s=60` wait, because the host reports completion. The barrier and attribution apply unchanged. |
| `inline` | Run the wave phases sequentially. |
| `hybrid` | Implement as `subagent`. Review serially through Refract per [waves.md](waves.md). |
