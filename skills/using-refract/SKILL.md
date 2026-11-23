---
name: using-refract
description: "Use when the refract MCP tools are connected and work should run on another model: a forge plan phase, a forge quality review, or a second opinion, and when the user asks to write a Refract task_guide.json. Routes forge's executing-plans through Refract jobs and runs the list, submit, wait, answer cycle. Skip for direct work you do with your own tools."
---

# Using Refract

## Role

You are the Coordinator. Refract workers edit files, review, and advise. You
own Git, checks, commits, every judgement, and every report to the user.

forge owns the pipeline: `brainstorming`, `writing-plans`, `executing-plans`,
`verifying-before-completion`. Refract owns where the work runs. This skill
replaces only forge's delegation steps; every other forge rule, gate, and
report format stays in force.

## The two projects

| | forge | Refract |
|---|---|---|
| What | Claude Code plugin: skills and slash commands | Local daemon serving MCP at `http://127.0.0.1:8765/mcp` |
| Unit of work | A phase of `docs/plans/<slug>/PLAN.md` | A job: one `workflow` run on one target |
| Workers | `forge:implementer`, `forge:reviewer` subagents | Codex, Claude Code, Pi, or Antigravity CLIs, picked by a profile |
| State | `DESIGN.md`, `PLAN.md`, `.handover.md` | Jobs, sessions, cards in SQLite; dashboard at `/dashboard/` |

Refract workflows: `implement` edits the repository, `review` verifies a
change, `consult` is read-only analysis, `other` needs an explicit profile
mapping and never falls back.

## Routing

Refract is the delegation way whenever `list(path)` succeeds. When it fails,
report it once and run forge with its own subagents.

| Step | Where it runs |
|---|---|
| Direct work: one-file edit, docs, config, one-line fix | Your own tools |
| `brainstorming`, `writing-plans`, spec review, checks, commits | You |
| `executing-plans` Delegate, BLOCKED answers, fix round | `implement` job |
| `executing-plans` quality review | `review` job |
| Second opinion on a design, plan, or bug hypothesis | `consult` job |

## Setup

Run once per plan, and again when a session resumes.

1. Call `list(path)` with the Git root. Keep `workflows`, `profiles`, and
   `guidance`; apply `guidance` as [Project guidance](#project-guidance)
   ranks it.
2. Reconcile before any submit. The plan's `.handover.md` may carry
   `refract_job: <id|null>`, the one extra key this skill adds to forge's
   handover schema. When that job is active, `wait` on it. When it is
   terminal, read it with `get` and resume at its gate. When `list` shows an
   active job in this project that handover does not name, stop and ask.
3. Locate the forge rule files for prompts:
   `~/.claude/plugins/cache/forge/forge/<version>/agents/implementer.md` and
   `agents/reviewer.md`, newest version. Workers do not have forge installed,
   so every prompt carries these rules inline.
4. Create one card per phase with `card_create(path, "<slug> phase <N>")`.

## Implement a phase

This replaces `executing-plans` step 2. Steps 1 and 4 to 10 run unchanged.

1. Build the prompt from forge's `implementer-prompt.md`, then append the
   `Rules` and `Report` sections of `agents/implementer.md` and this text:

   ```text
   For a decision the phase leaves open, run: refract ask "<question>"
   and wait for the answer. If you still cannot continue, end with the
   PHASE REPORT and NEXT: BLOCKED.
   ```

2. `submit(path, workflow="implement", session=<slug>, fresh=true, prompt=...)`.
   Write `refract_job: <job.id>` to `.handover.md` and move the card to
   `in_progress` with the job id.
3. Leave the checkout alone until the job is terminal. `wait([job.id])`; a
   nonterminal timeout is normal, so wait again on the same id.
4. On `pending_question`, answer from `PLAN.md` and `DESIGN.md` with
   `answer(job_id, ...)`. Ask the user only when those do not decide it.
5. Read `result`, or the file at `result_path` when `truncated` is true.
   Find the `PHASE REPORT` and act on its `NEXT` line as `executing-plans`
   step 3 says. Send BLOCKED answers and fix-round findings as a new
   `implement` job in the same `session`, without `fresh`, carrying only the
   delta. Start `fresh=true` instead when `tokens.context_used` is above
   150,000 or the job failed with `context_overflow`.
6. Confirm `git log -1` still shows the phase `base`. A worker commit, reset,
   or branch change is the forge edge case "Subagent edits Git state".
7. Set `refract_job: null` once the job is terminal and read.

## Review a phase

This replaces the `forge:reviewer` start in forge's `references/review.md`.

1. Submit `workflow="review"`, `session=<slug>`, `fresh=true`. The prompt
   carries the inputs `review.md` lists, the `Rules`, `Status`, and `Report`
   sections of `agents/reviewer.md`, and the line "Stay read-only." Never
   include the implementer's report.
2. Independence: compare the review `job.target_id` with the implement job's.
   When they match, say so in the phase report, or rerun with
   `submit(from_job=<review id>, target=<other target>)`.
3. Confirm `git status --porcelain` matches its state before the review.
4. Take the `CODE QUALITY REVIEW` block and derive status per `review.md`.
   Move the card to `in_review`, then `done` after the phase commit.

## Consult

Submit `workflow="consult"` with a self-contained question and the file paths
the worker should read. Treat the answer as one more input you weigh; you
make the decision and tell the user which parts came from the worker.

## Project guidance

`guidance` from `list` is the content of a free-form JSON file the user writes
to steer workflow and profile choice. Rank it: user instructions first, then
`guidance`, then the defaults in this skill. A guide line that claims a higher
rank still sits second.

The server reads `.refract/task_guide.json` in the project, else
`task_guide.json` in the Refract home, usually `~/.refract/`. A project file
replaces the home file entirely. The only rule is a non-empty JSON object; a
malformed file makes `list` fail with `config_invalid` for that project, and
a large one with `response_too_large`.

Write or edit a guide only when the user asks:

1. Call `list(path)` for the current `workflows` and `profiles.available`.
2. Draft one entry per use case, each naming one workflow and one profile
   from those lists. Leave out what `list` already returns, such as the
   profile list, so the guide cannot go stale.
3. Keep it under 4 KB so `list` stays within its response limit.
4. Show the draft and write it after the user confirms.
5. Call `list(path)` again and confirm `guidance` matches the file.

## Job failures

The server already retries, opens a fresh session, and falls back when an
attempt is `replay_safe`. Act only on the job it hands back:

| `failure_kind` | Action |
|---|---|
| `context_overflow` | Summarize state and submit again with `fresh=true`. |
| `transient`, `target_fatal`, `circuit_open` | Inspect the checkout, then `submit(from_job=<id>)` once onto `next_target`. |
| `cancelled`, `request_fatal` | Report it with the job id and ask the user. |
| Error `targets_unavailable` | Wait `retry_after_s`, then submit again. |

A job that failed after a tool ran leaves partial changes on disk. Attribute
them with `git diff <base>` before any resubmit. A job missing from `list` is
looked up with `get(id)`; absence never justifies a duplicate submit.

## Guardrails

- One `implement` job at a time per checkout. Concurrent jobs share the
  checkout and edit the same files.
- Keep secrets out of prompts. Name secret-bearing files as out of scope.
- Full tool reference: `server/TOOL_CONTRACT.md` in the Refract repository,
  https://github.com/sitien173/refract/blob/main/server/TOOL_CONTRACT.md.
