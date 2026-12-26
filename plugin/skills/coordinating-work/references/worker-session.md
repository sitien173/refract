# Worker Session

This file owns when a plan continues a worker and when it starts a new one. The board state key `session` selects the
mode, and `writing-plans` asks the user for it. A missing key reads as `long-lived`. Refract jobs follow
[Sessions](tool-contract.md#sessions).

## Modes

- **`long-lived` (default).** One worker session across all phases. A new one starts only after a context overflow, a
  dead session, or in a multi-phase wave.
- **`auto`.** Decide at each job: continue the session, or pass `fresh=true` (external job) or launch a new host agent
  (`hybrid`). Record the reason in a `decision` post. Start a new session when one of these applies:
  - The phase shares no files or context with the earlier phases.
  - The worker context is almost full.
  - The worker repeats a failed method.

## Host agent

- **Teammate.** Agent Teams is available when `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` in an interactive session. Pass
  `name` (`refract-worker-<slug>`) on the Agent call, and continue the teammate with `SendMessage` to that name.
- **Sub-agent.** Without Agent Teams, pass no name, and continue the sub-agent by its agent ID with `SendMessage`.
- A name works once in a session. A replacement worker gets the suffix `-2`, `-3`, and so on.
- A message to a busy agent waits until its turn ends.

For each later phase, resumed job, and `FIX:` job of a continued worker, send the Host
Continuation of [worker-prompt.md](../../executing-plans/worker-prompt.md). Its marker opens a new host job with its own
`result` post.

## New host agent

Under both modes, launch a new host agent when one of these applies, and record the reason in a `decision` post:

- A worker stops with `CONTINUE_CONTEXT` at about 75% of its context window. Post its handoff as a `note`, and
  launch a new worker with a new marker for the same phase.
- The earlier agent died, or `SendMessage` cannot reach it, for example after the host session restarted.
- The job runs in a multi-phase wave. One agent runs one job at a time, so continue the plan worker for the first wave
  phase only.

Later jobs continue the newest worker. Review and advise host agents are new for each review, so that no reviewer holds
the implementation conversation.
