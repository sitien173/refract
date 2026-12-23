# Plan Follow-up

This file owns the questions that `writing-plans` asks after it writes the plan and the board. Execution never
starts with an implicit default.

## Before the call

1. Show a short plan summary: the phases, the waves, and the plan `**Commit:**` line.
2. List the four Rigor values of [rigor.md](../../coordinating-work/references/rigor.md#values), one line each.
   Rigor `quick` and `reviewed` run no plan, so a plan runs under `full` or `planned`.
3. List the four Executor values of [executors.md](../../coordinating-work/references/executors.md#values), one line
   each, in the order of the table below.

## Questions

Ask these questions in one `AskUserQuestion` call. Give the options in the order of the table, and label the default
option `(Recommended)`. Skip a question whose value the user already pinned, and keep the pinned value.

| Question | Options, in this order | Default |
|---|---|---|
| Executor | `hybrid`, `subagent`, `external`, `inline` | `hybrid` |
| Quality review gate | `apply` (Rigor `full`), `disable` (Rigor `planned`) | `apply` |
| Worker session | `long-lived`, `fresh` per phase | `long-lived` |
| Next step | `executing-plans` (phase by phase), `executing-plans-autonomously` (full run), stop and review the plan | `executing-plans` |

- **Executor.** `hybrid` implements through a `refract:worker` host job and reviews through Refract. A plan with
  `**Parallel:** workspaces` needs `external`: then ask with `external` first and say why.
- **Quality review gate.** `apply` runs the independent quality review of Gate 3. `disable` skips it and records
  Quality as `PASS_WITH_DEBT` per [rigor.md](../../coordinating-work/references/rigor.md#status-without-quality-review).
- **Worker session.** `long-lived` keeps one worker session across the phases of the plan. `fresh` starts one worker
  session for each phase. Read [Sessions](../../coordinating-work/references/tool-contract.md#sessions) and
  [Worker session](../../coordinating-work/references/worker-session.md).

## After the answers

1. Read the board, then write the board state with `board_write op=state`: `executor`, `rigor` (`full` for
   `apply`, `planned` for `disable`), and `session`. Keep every other state key.
2. Note the answers in one `decision` post, such as
   `Follow-up: Executor hybrid, Rigor full (quality review applied), session long-lived, next executing-plans.`
3. Load the skill that the user chose. For "stop and review the plan", stop and leave the board `ACTIVE`.

When `AskUserQuestion` is missing or its own call fails, ask in chat with the same numbered options, per
`using-refract`.
