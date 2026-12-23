# Worker Session

This file owns how many worker sub-agents a plan starts under Executors `subagent` and `hybrid`. The board state key
`session` selects the mode, and `writing-plans` asks the user for it. A missing key reads as `long-lived`.
Refract jobs follow [Sessions](tool-contract.md#sessions).

## Modes

- **`long-lived`.** Keep one worker sub-agent for the plan. Launch it once with the Agent `name`
  `refract-worker-<slug>`. For each later phase, resumed job, and `FIX:` job, open a new host job, then continue the
  same sub-agent with `SendMessage` per the Host Continuation in
  [worker-prompt.md](../../executing-plans/worker-prompt.md). Each job still has its own host job and its own
  `result` post.
- **`fresh`.** Launch a new worker sub-agent for each job, per [executors.md](executors.md#running-jobs).

## New worker

Under `long-lived`, launch a new worker sub-agent, named `refract-worker-<slug>-<n>` with the next number, when one
of these applies. Record the reason in a `decision` post.

- The earlier sub-agent failed, or it took a wrong direction that it must drop.
- The earlier sub-agent reported that its context is full.
- `SendMessage` cannot reach the name, for example after the host session restarted.
- The job runs in a multi-phase wave. One sub-agent runs one job at a time, so continue the plan worker for the first
  wave phase only.

Later jobs continue the newest worker. Review and advise sub-agents stay new for each review, so that no reviewer holds
the implementation conversation.
