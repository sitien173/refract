# Executors

This file owns the Executor axis: who runs implement, review, and advise
work. [review.md](review.md) owns the review gate. The Refract job rules in
[tool-contract.md](tool-contract.md) apply to Refract jobs and, where they say
so, to host jobs.

## Values

| Executor | Implement | Advise |
|---|---|---|
| `hybrid` (default) | Host agent: a teammate when Agent Teams is available, else a sub-agent | External Refract job (`advise`) |
| `external` | External Refract job (`worker`) | External Refract job (`advise`) |

A host agent is a `refract:worker` agent that you launch with the Agent tool: a teammate or a sub-agent.

Agent Teams is available when `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` in an interactive session.

Every Executor needs the Refract daemon for Execute and Review, because the board and the
checkpoints live there. Refract jobs and host jobs read the board and post on it as the job.

## Selection

Take the first value that exists:

1. An override in the request, such as `--executor external`.
2. `executor` in the board state.
3. `hybrid`.

`--executor` accepts only `hybrid` and `external`. Reject any other value and list both.
An old board value reads as [board.md](board.md#field-rules) gives. Direct work uses no Executor.

A plan override is written to the board `executor`, and the phase report
records the change. Later resumes reuse it. The override applies from the next
job. An active Refract job must be terminal or cancelled first, and a running
host job must be cancelled first.

## Fallback

| Executor | First reviewer | Fallback |
|---|---|---|
| `hybrid` | `/code-review` per [host-review.md](host-review.md) | External `review` job |
| `external` | External `review` job | `/code-review` per [host-review.md](host-review.md) |

An external worker, reviewer, or adviser is missing when no listed profile maps its agent. `/code-review` is
missing as [host-review.md](host-review.md#failures) says.

- With no host agent tool, `hybrid` becomes `external`.
- With no external worker, `external` becomes `hybrid`.
- When the first reviewer is missing, use the fallback.
- With no reviewer at all, record Quality as `PASS_WITH_DEBT` with debt "Quality not reviewed", owner `user`.
- With no external adviser, continue without advice and record the reason.

When the daemon is down, no Executor helps: stop Execute and Review and report "Start `refract serve`".
When the host has no agent tool and no external worker exists, stop Execute and report both.

- `executing-plans` and other interactive skills ask the user once, then
  continue with the answer.
- `executing-plans-autonomously` switches without asking and records the
  decision in a `decision` post.

Planning continues while an Executor is unavailable.

## Running jobs

**`external`.** Follow [tool-contract.md](tool-contract.md) and the Coordinator
gates unchanged.

**`hybrid`.** Implement with a host agent, review per [host-review.md](host-review.md), and advise as `external`.
Each host agent and each `/code-review` run is a host job, a Refract job record that the plugin hooks open and close.
It shows on the dashboard and counts for `review_of`.

1. Write the marker line `[refract-job plan=<slug> phase=<N> role=worker]` on its own line, at the start of
   the line, in the launch prompt or in the `SendMessage` text. Only [host-review.md](host-review.md) uses
   `role=review`. Write one marker in each call, and send no marker in a broadcast. The hook opens the job, replaces the
   marker with `Refract job ID: <id>`, and leaves the permission decision to the user's rules. It denies the call
   when the job does not open.
2. Launch `refract:worker` for implement work. With Agent Teams, pass `name`
   (`refract-worker-<slug>`) on the Agent call, so the host agent is a teammate.
   Without it, pass no name: the host agent is a sub-agent, and you continue it
   by its agent ID with `SendMessage`. When a plugin agent is unavailable, launch a
   general sub-agent with the same prompt. The implement prompt is the Host
   Envelope in `worker-prompt.md`. It does not hold the phase
   request: the host agent reads it with `refract board prompt --job <id>`.
   `refract:worker` runs on Sonnet unless you launch it with another model.
   [worker-session.md](worker-session.md) says when to continue a worker and
   when to launch a new one.
3. Get the job ID from `list(path)` or from the phase row. The server writes
   `impl_job` or `fix_jobs` when the job opens, so read the board again before the next write:
   it needs the new revision. When the host denies the launch after the job opened, `cancel` the job.
4. Read the reply with `wait(job_ids)`. A teammate message arrives only when your turn ends, so do not wait for it.
   The hook closes the job as `succeeded` when the reply holds an ERP block. Post no copy of
   its notes or reply: the worker posts its own `note` posts, and the
   server writes the reply as the `result` post of a `succeeded` job.
- Keep secrets out of the prompt, as for a Refract job.
- A `refract ask` of the host agent is the `pending_question` of its host job.
  Answer with `answer(job_id, answer, question_id)` under the claim rule in
  [SKILL.md](../SKILL.md#gate-2-execute). A question by SendMessage arrives as a
  message. When the host agent returns `BLOCKED`, the Gate 2 bounds apply, and a
  resumed or `FIX:` host agent gets a new marked call.
- **A reply with no block.** When the host agent ended and its job is still `running`, the reply had no ERP
  block. `cancel` the job, then send one marked message that asks for the ERP block.
- **Cancel.** `cancel` closes a host job as `cancelled`. Then stop the host agent in the host.
  `submit(from_job=<host job>)` returns `invalid_request`; send a new marked call.
- **Lease.** A host job lease ends `[daemon] host_job_lease_s` (default 3600 s) after the last `refract` call
  of the host agent or the last change of a sub-agent transcript of the session. Past it, or after a daemon
  restart, the job becomes `interrupted` and its token stops working. That does
  not prove the host agent stopped: confirm it ended before validation or a
  restore.
- **No board access.** When the prompt that the host agent received still has the `[refract-job` line, the hooks
  did not run. When that happens, or `refract board prompt --job` fails, the host agent
  makes no edits and returns `NEXT: BLOCKED`. `cancel` a job that is still `running`, then
  launch the host agent again with no marker and the full phase request in the
  prompt. It returns its notes in its reply, and you post them as `note` posts.
- When a host agent fails or returns unusable output, `cancel` a job that is still `running`
  and inspect its local effects with a `candidate` capture. Then launch one new host agent once,
  with a new marker. After that, report the failure.

A host agent launch and a `/code-review` call each count as a submission for the source freeze.

## Review independence

| Reviewer | Highest Quality status |
|---|---|
| Refract `review` job | `PASS` |
| Refract `review` job on the worker's backend and model | `PASS_WITH_DEBT`, debt "Quality reviewed by the worker's model", owner `user` |
| A `/code-review` run in a separate context on a phase that a host agent or an external worker implemented | `PASS` |
| The Coordinator, on a phase that it implemented itself | `PASS_WITH_DEBT`, debt "Quality self-reviewed", owner `user` |

## Resume

| Executor | Reconcile from |
|---|---|
| `external` | The Coordinator resume table |
| `hybrid` implement | The Coordinator resume table. A host job that is still `running` belongs to a session that ended: confirm the host agent stopped, `cancel` the job, capture a `candidate`, and continue from the table. |
| `/code-review` review | [host-review.md](host-review.md#failures) |
| Refract `review` job | The resume table for Refract review jobs |

## Waves

| Executor | Wave behavior |
|---|---|
| `external` | [waves.md](waves.md) unchanged |
| `hybrid` | Send one marked call for each wave phase. Continue the plan worker for the first wave phase, and launch one new host agent for each other wave phase on the project directory, each with its own claims and the wave worker rules in its `prompt` post. Skip the round-robin `timeout_s=60` wait, because the host reports completion. Read each reply with `wait`. The barrier and attribution apply unchanged. Review serially per [waves.md](waves.md), with the reviewers of [Fallback](#fallback). |
