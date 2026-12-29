---
name: coordinating-work
description: "Use for work that runs the full gate: multi-phase or multi-component changes, risky or design-dependent work, or any request for a plan. Load it before any Plan, Execute, or Review action and when resuming an interrupted plan. Skip it for direct work."
compatibility: Execute and Review require a running Refract server. Git is optional.
---

# Coordinating Multi-Model Work

## Role

You are Coordinator. This skill owns Refract orchestration, phase gates,
checkpoints, and the plan board. Workers edit files. You judge, record, and report.

## Terms

- **Slug**: the plan identity in `docs/plans/<slug>/`. Lowercase kebab-case,
  confirmed with the user when the first plan artifact is written, fixed once
  the board exists. The slug is also the board slug and the `session`. Refract
  runs a board phase job under the session `<slug>:phase:*`, or `<slug>:phase:<N>` in a wave, so pass the
  plain slug: `submit` rejects a `session` that contains `:phase:`.
- **`<N>`**: the phase number.
- **Plan files**: `PLAN.md` and `DESIGN.md` in `docs/plans/<slug>/`. These are
  the only project files you edit during a plan.
- **Board**: the Refract record of one plan: state, phases, claims, posts, and
  checkpoints. Read [references/board.md](references/board.md).
- **Checkpoint**: a Refract snapshot of the project files. Read
  [references/checkpoints.md](references/checkpoints.md).
- **Claims**: the paths that a phase may change, set on the board.
- **Worker checks**: every command under the phase `Worker Checks`. They run the tests for the phase files
  and any build whose output the phase commits. For final verification, the worker runs only these, or the `Verification Checks`
  when a phase of an older plan has no `Worker Checks`.
- **Phase validation**: proof that each worker check passed on the candidate, from
  [worker evidence](../verifying-before-completion/SKILL.md#worker-evidence) or from your own run.
- **Final checks**: the plan `Final Checks`, run per [checkpoints.md](references/checkpoints.md#final-checks).

## Working rules

These rules apply to you, every worker, and every reviewer.

1. After an edit, run the tests of the changed part once. Run the full suite once, in the final checks.
2. Do not run a passing check again unless a later edit affects it. Do not measure your own performance.
3. Write an out-of-scope finding as a `note`. Do not fix it.
4. Investigate a complex bug or a high-risk change to its root cause before the edit.

## Executor and Gate

- **Executor** decides who runs implement, review, and advise work:
  `hybrid` (default) or `external`. Read
  [references/executors.md](references/executors.md) for selection, fallback,
  and how each Executor runs a job.
- **Gate**: a plan runs the full gate. The board key `quality_review` holds the review strategy:
  `phase`, `big`, `plan`, or `off`, per [references/review-strategies.md](references/review-strategies.md).
- **Session** is `long-lived` (default), one worker session across the phases, or
  `auto`, where you decide at each job. Read [tool-contract.md](references/tool-contract.md#sessions)
  and [worker-session.md](references/worker-session.md).

The Refract calls below describe Executor `external`. `hybrid` runs the
same gates and checkpoint rules through `executors.md`. Under
`hybrid`, each host agent is a host job: write the marker line that
`executors.md` gives, read the reply with `wait`, and post no copy of its notes or reply.

## Scout Delegation

Keep your own context small. Send gathering, summary, and report work to the
read-only `refract:scout` sub-agent per [references/scouts.md](references/scouts.md).
It runs on Haiku. Its report is input for you, not a phase result: it opens no
host job, binds to no phase, and is no submission.

## Refract Contract

Read [references/tool-contract.md](references/tool-contract.md) before the
first Refract call in a session. It owns routing, admission, privacy, session
reuse, waiting, result truncation, and recovery. Apply it to every submit,
wait, and recovery.

Canonical gates use the `worker` and `review` agents; `brainstorming` uses `advise`.
Use the plan slug as `session` and pass `phase=<N>` to bind a job to its phase.
Call `list(path)` once per phase.
Put the complete phase request in a self-contained `submit.prompt`:

- repository change → `worker`
- code-quality review → `review`
- analysis or advice → `advise`
- other explicitly supported work → `general` or another agent that `list` returns

Use a recommended profile or omit it for the default.

## Checkpoint Ownership

You own every checkpoint, every restore, and the optional end commit. Refract
captures, diffs, and restores only when you call `checkpoint`. It never
commits, resets, or checks Git state.

- Git is optional. Never require a branch, a clean tree, or a Git repository.
- Capture the phase `base` before each implement job and a `candidate` after
  it, so each diff holds only the changes of that job. A dirty tree does not
  block submission, because `base` holds the earlier changes.
- While a project job is active, edit only the plan files and the board.
  After submission, do not edit source files until that job is terminal.
  A host agent launch counts as a submission.
- Workers see every file. Keep secrets out of prompts and posts, and name
  secret-bearing files as out of scope in the phase prompt.
- Submit sequential jobs one at a time. Verify each result before the next.
  Jobs of a multi-phase wave are the sole exception; see
  [references/waves.md](references/waves.md).
- Make no commit, branch, ref, or history rewrite during a plan. The only Git
  write is the optional end commit in
  [checkpoints.md](references/checkpoints.md#consolidation).

## Setup and Resume

1. Pass the project directory, or any directory inside it, as `path` to
   `list(path)`. Inside Git, Refract uses the Git root. Outside Git, it uses
   the directory itself. If unavailable, report it once: planning continues,
   and Execute and Review wait for the daemon. Tell the user "Start `refract serve`".
2. Read the board with `board_read(path, slug)`. It returns post headers, not
   bodies; read a body with `post_ids`. Without a board, `writing-plans`
   creates it.
3. Reconcile with `list(path)`, the board phase rows, and the checkpoints; act
   on the first match:

| Board | Jobs | Action |
|---|---|---|
| Unreachable, because the daemon is down | Unknown | Stop. Report "Start `refract serve`", then resume from this table. |
| Phase row names a host job | That job `running` | The session that launched it ended. Confirm the host agent stopped, `cancel` the job, capture a `candidate`, and continue from this table. |
| Phase row names a job | That job active | Wait for it. No source edits. |
| Phase row names a job | That job terminal, also `interrupted` after a daemon restart | Capture a `candidate` when none exists after that job. Read its result and resume at its gate. |
| No pending job | None active | Continue from `next_action`. |
| Any | Active job of this session absent from the board | Stop. Report the job ID and ask. |
| `board_write` returned `invalid_state` for a stale revision | Any | Read the board again, apply your change to the new state, and write again. |
| Any other combination | | Stop. Report the board, job, and checkpoint states and ask. |

## Gate 1: Plan

1. Confirm scope, acceptance criteria, risks, worker checks, and final checks.
2. Split work that one implementation job cannot safely own.

Emit:

```text
# ROUTE
- Executor: hybrid | external
- Quality review: phase | big | plan | off
- Sequence: worker -> review
- Implement Profile: <name | default>
- Review Profile: <name | default>
- Implement Reasoning: <value | default>
- Review Reasoning: <value | default>
- Reason: <one line>
- Done When: <worker checks>
```

## Gate 2: Execute

For folder plans, `executing-plans` owns the phase `prompt` post, the claims,
and the phase `base` capture.

1. Submit one prompt-only `worker` job with the saved route and `phase=<N>`,
   built from [worker-prompt.md](../executing-plans/worker-prompt.md).
   Pass `Implement Reasoning` as `submit(reasoning=...)`; `default` sends no
   override. The worker reads its phase request with `refract board prompt`.
   Under `hybrid`, run the same prompt per
   [executors.md](references/executors.md#running-jobs).
2. Record the job ID on the phase row, then wait for the terminal result.
   Answer each `pending_question` from the plan or the user with
   `answer(job_id, answer, question_id)`. **Claim rule:** before an answer
   that grants a path outside the phase claims, add the path to the phase
   `Files` in `PLAN.md`, set the claims with `board_write op=claims` (it
   replaces the claims of the phase, so list the old paths too), and post a
   `decision` that names the question and the path. Then answer.
3. Capture a `candidate` and diff it against the phase `base`. Compare the
   changed paths with ERP `FILES MODIFIED` and the phase claims. A path in
   `unclaimed` or claimed by another phase is a specification failure for Gate 3.
4. Act on the ERP `NEXT` line, not on the job state:

| Outcome | Action |
|---|---|
| `TASK_COMPLETE` | Complete phase validation. The candidate counts for review only after phase validation passes. |
| `BLOCKED` | The candidate does not count. Answer each `CLARIFICATIONS NEEDED` item from the plan or the user, then submit one resumed job carrying only the answers. For an escalation item, apply a remedy below instead. |
| `CONTINUE_CONTEXT` | Validate what exists. Submit one resumed job saying "Continue Phase <N>". Under `hybrid`, launch a new worker per [worker-session.md](references/worker-session.md#new-host-agent). |
| ERP block or `NEXT` missing | Submit one resumed job asking for the ERP response of the current state. |
| Job failed, cancelled, or interrupted | Partial changes remain on disk, and the candidate diff shows them. Report them, then read `failure_kind` and apply [Recovery](references/tool-contract.md#recovery): `submit(from_job=<job id>)` once onto `next_target` if the prompt and file set still hold; otherwise submit a new job. The server already retries, opens a fresh session, and falls back on its own when `replay_safe`, and it resumes once after an eligible transient provider error, as the tool contract describes. |

When a `BLOCKED` item
reports missing context, failed fixes, or a task beyond the worker, take the first
remedy that fits and that did not already fail for the item. Each remedy counts as
one `BLOCKED` round.

1. Give the missing context, path, or ruling in the resumed job. Before a job that
   adds a path, add the path to the phase in `PLAN.md`, to the phase claims, and
   to a new `prompt` post.
2. Run the job again on another target or with a higher reasoning level. When the
   blocked job has a complete prompt and `fresh=true`, use `submit(from_job=<job id>)`
   for `next_target`, or this call for the same target:
   `submit(from_job=<job id>, target=<last target>, reasoning=<level>)`.
   Otherwise, reconcile the partial changes and submit a new complete prompt with
   `fresh=true` and another `profile` or a higher `reasoning`. Without `from_job`,
   `submit` does not accept `target`.
3. Split the task in a new `prompt` post and submit the first part. Submit each
   next part after the previous part returns `TASK_COMPLETE`. Complete phase validation
   only after the last part.
4. For a plan defect, rule on the smallest plan change and record the ruling in
   a `decision` post. Ask the user when the change alters the confirmed design.

Bounds: two `BLOCKED` rounds, two continuations, and one ERP re-request per
phase. Past a bound, or on any unanswerable clarification, set the board
`BLOCKED` and report. A `from_job` submit does not reset the files. All
recovery is yours, through checkpoints.

## Gate 3: Review

After the validated candidate exists, run
[references/review.md](references/review.md): specification review, then
independent quality review, then the bounded review-fix loop.
[executors.md](references/executors.md#fallback) names the reviewer, and
[references/host-review.md](references/host-review.md) runs `/code-review`. Pass
`Review Reasoning` as `submit(reasoning=...)` for `review` jobs, and
`Implement Reasoning` for `FIX:` jobs; `default` sends no override. Skip the quality review of a phase
that the review strategy does not review.

Derive each status by the first matching rule:

| Findings | Status |
|---|---|
| Any correctness or security finding | `FAIL` |
| Any other blocking finding | `FAIL` |
| Only non-blocking findings, each with a named owner | `PASS_WITH_DEBT` |
| None | `PASS` |

Record debt with its owner in a `review` post and with `board_write op=debt_add`.
Set `spec_status` and `quality_status` on the phase row with `op=phase`.

```text
# CODE QUALITY REVIEW
- Status: PASS | PASS_WITH_DEBT | FAIL
- Findings: <severity, path, line, actionable fix>
- Scope checked: <paths>
```

```text
# REVIEW
- Spec Status: PASS | PASS_WITH_DEBT | FAIL
- Quality Status: PASS | PASS_WITH_DEBT | FAIL
- Next: done | debt + owner | retry/clarify
```

## Board

Read [references/board.md](references/board.md) before creating or writing a
board. Track plan progress per [references/progress.md](references/progress.md).

| Status | Meaning | Action |
|---|---|---|
| `ACTIVE` | `next_action` is runnable. | Continue. |
| `BLOCKED` | Waiting on the user. `next_action` names what is needed. | Show `next_action`; continue once the user resolves it. |
| `DONE` | Plan finished and verified per [checkpoints.md](references/checkpoints.md#consolidation). | Report completion and stop. |
