# Plan Follow-up

This file owns the questions that `writing-plans` asks after it writes the plan and the board. Execution never
starts with an implicit default.

## Before the call

Ask only after the user confirms the written plan.

1. Show a short plan summary: the phases with their `**Scope:**` marks, the waves, and the plan `**Commit:**` line.
   When no phase is big, warn that `big` then gives no quality review.
2. List the two Executor values of [executors.md](../../coordinating-work/references/executors.md#values), one line
   each, in the order of the table below.

## Questions

Ask these questions in one `AskUserQuestion` call. Give the options in the order of the table, and label the default
option `(Recommended)`. Skip a question whose value the user already pinned, and keep the pinned value.

| Question | Options, in this order | Default |
|---|---|---|
| Executor | `hybrid`, `external` | `hybrid` |
| Review strategy | `phase`, `big`, `plan`, `off` | `phase` |
| Worker session | `long-lived`, `auto` | `long-lived` |
| Next step | `executing-plans` (phase by phase), `executing-plans-autonomously` (full run), stop and review the plan | `executing-plans` |

- **Executor.** `hybrid` implements through a `refract:worker` host agent and reviews with `/code-review`.
  `external` implements and reviews through Refract jobs.
- **Review strategy.** `phase` reviews each phase, `big` reviews the big phases, `plan` reviews the whole plan once,
  and `off` reviews none. Read [Review strategies](../../coordinating-work/references/review-strategies.md).
- **Worker session.** `long-lived` keeps one worker session across the phases of the plan. `auto` lets the
  Coordinator decide at each job whether to start a new worker session. Read [Sessions](../../coordinating-work/references/tool-contract.md#sessions) and
  [Worker session](../../coordinating-work/references/worker-session.md).

## After the answers

1. Read the board, then write the board state with `board_write op=state`: `executor`, `quality_review` (the chosen
   strategy), and `session`. Keep every other state key.
2. Note the answers in one `decision` post, such as
   `Follow-up: Executor hybrid, quality review phase, session long-lived, next executing-plans.`
3. Load the skill that the user chose. For "stop and review the plan", stop and leave the board `ACTIVE`.

When `AskUserQuestion` is missing or its own call fails, ask in chat with the same numbered options, per
`using-refract`.
