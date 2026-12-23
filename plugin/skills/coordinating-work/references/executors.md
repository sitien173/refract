# Executors

This file owns the Executor axis: who runs implement, review, and advise
work. [rigor.md](rigor.md) owns which gates run. The Refract job rules in
[tool-contract.md](tool-contract.md) apply to Refract jobs and, where they say
so, to host jobs.

## Values

| Executor | Implement | Review | Adviser |
|---|---|---|---|
| `external` | `worker` job through Refract | `review` job through Refract | `advise` job through Refract |
| `subagent` | `refract:worker` as a host job | New read-only `refract:reviewer` as a host job | New read-only `refract:reviewer` as a host job |
| `inline` | The Coordinator | The Coordinator | The Coordinator |
| `hybrid` | `refract:worker` as a host job, or the Coordinator when the host has none | `review` job through Refract | `advise` job through Refract |

`external` is the default and keeps the behavior from before Executors existed.
Only `external` runs a plan with `**Parallel:** workspaces`, per [workspaces.md](workspaces.md).

Every Executor needs the Refract daemon for Execute and Review, because the board and the
checkpoints live there. Refract jobs and host jobs read the board and post on it as the job.
Under `inline`, the Coordinator posts its own records.

## Selection

Take the first value that exists:

1. An override in the request, such as `--executor subagent`.
2. `executor` in the board state.
3. `external`.

Under Rigor `quick`, use `inline` unless the request overrides it. Reject an
unknown value and list the four values.

A plan override is written to the board `executor`, and the phase report
records the change. Later resumes reuse it. The override applies from the next
job. An active Refract job must be terminal or cancelled first, and a running
host job must be closed first.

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

**`subagent`.** Each sub-agent runs as a host job, a Refract job record that
you open and close. It shows live steps on the dashboard and counts for
`review_of`.

1. Call `open_host_job(path, session=<slug>, phase=<N>, agent=worker|review,
   model=<Agent alias>, prompt)`. `prompt` is the launch prompt. The response
   holds `{job}`. The token goes to a file on the daemon host, never into a
   response.
2. Record `job.id` on the phase row right away: `impl_job`, `review_job`, or
   `fix_jobs`.
3. Launch `refract:worker` for implement work and `refract:reviewer` for
   review or advise work. When the plugin agent is unavailable, launch a
   general sub-agent with the same prompt and tell review or advise sub-agents
   to work read-only. The implement prompt is the Host Envelope in
   `worker-prompt.md` with the job ID. It does not hold the phase request:
   the sub-agent reads it with `refract board prompt --job <id>`.
   `refract:worker` runs on Sonnet unless you launch it with another model.
   Pass the alias it runs on, such as `sonnet`, as `model` in step 1.
   Under the board `session` `long-lived`, continue one worker per [worker-session.md](worker-session.md).
4. Tell a review or advise sub-agent that it is read-only. Give a review
   sub-agent only the `patch_path`, FILES MODIFIED, criteria, and check results,
   never the implementation conversation. A review sub-agent posts nothing.
5. When the sub-agent returns, call `close_host_job(job_id, state, result=<reply>)`.
   Use `succeeded` with the full reply, or `failed` with `error` when the
   sub-agent failed or returned output that you cannot use. Post no copy of
   its notes or reply: the worker posts its own `note` posts, and the
   server writes the reply as the `result` post of a `succeeded` job.
- Keep secrets out of the prompt, as for a Refract job.
- A `refract ask` of the sub-agent is the `pending_question` of its host job.
  Answer with `answer(job_id, answer, question_id)` under the claim rule in
  [SKILL.md](../SKILL.md#gate-2-execute). A question by SendMessage arrives as a
  message. When the sub-agent returns `BLOCKED`, the Gate 2 bounds apply, and a
  resumed or `FIX:` sub-agent gets a new host job.
- **Cancel.** `cancel` and dashboard Cancel and Retry reject a host job. Stop
  the sub-agent in the host, then call `close_host_job` with `state=cancelled`.
  `submit(from_job=<host job>)` returns `invalid_request`; open a new host job.
- **Lease.** Each `refract` call of the sub-agent renews the lease of
  `[daemon] host_job_lease_s` (default 3600 s). Past it, or after a daemon
  restart, the job becomes `interrupted` and its token stops working. That does
  not prove the sub-agent stopped: confirm it ended before validation or a
  restore. A `close_host_job` on a closed job returns `invalid_state`; use the
  reply that you hold.
- **No board access.** When `refract board prompt --job` fails, the sub-agent
  makes no edits and returns `NEXT: BLOCKED`. Close the job as `failed`, then
  launch the sub-agent again with no job ID and the full phase request in the
  prompt. It returns its notes in its reply, and you post them as `note` posts.
- When a sub-agent fails or returns unusable output, close its job as `failed`
  and inspect its local effects with a `candidate` capture. Then open a new host
  job and launch one new sub-agent once. After that, report the failure.

**`inline`.** Edit the files yourself. Post your notes as `note` posts and the
ERP block as a `result` post, then run the same checks. The Gate 2 capture,
diff, and claim rules apply unchanged.

**`hybrid`.** Implement as `subagent`, or as `inline` when the host has no
sub-agent tool. Record the actual worker in a `decision` post. Review and
consult as `external`.

A sub-agent launch counts as a submission for the source freeze.

## Review independence

| Reviewer | Highest Quality status |
|---|---|
| Refract `review` job | `PASS` |
| Refract `review` job on the worker's backend and model | `PASS_WITH_DEBT`, debt "Quality reviewed by the worker's model", owner `user` |
| New sub-agent without the implementation context | `PASS` |
| The Coordinator under `inline` | `PASS_WITH_DEBT`, debt "Quality self-reviewed", owner `user` |

## Resume

| Executor | Reconcile from |
|---|---|
| `external` | The Coordinator resume table |
| `subagent`, `hybrid` implement | The Coordinator resume table. A host job that is still `running` belongs to a session that ended: confirm the sub-agent stopped, call `close_host_job` with `state=failed`, capture a `candidate`, and continue from the table. |
| `inline` | The board posts and the checkpoints |
| `hybrid` review | The resume table for Refract review jobs |

## Waves

| Executor | Wave behavior |
|---|---|
| `external` | [waves.md](waves.md) unchanged, or [workspaces.md](workspaces.md) |
| `subagent` | Open one host job for each wave phase. Continue the plan worker for the first wave phase under `long-lived`, and launch one new sub-agent for each other wave phase on the project directory, each with its own claims and the wave worker rules in its `prompt` post. Skip the round-robin `timeout_s=60` wait, because the host reports completion. Close each job when its sub-agent returns. The barrier and attribution apply unchanged. |
| `inline` | Run the wave phases sequentially. |
| `hybrid` | Implement as `subagent`. Review serially through Refract per [waves.md](waves.md). |
