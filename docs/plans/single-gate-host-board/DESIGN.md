# Single Gate and Host Agents on the Board Design

**Status:** Confirmed 2026-12-25
**Consultation:** skipped - the user cancelled the advise job

## Purpose

Refract has too many modes. Rigor has 4 values, Executor has 4, and parallel phases have 2 mechanisms. The Coordinator
spends context on choosing between them, and host agents reach the board only when the Coordinator remembers two extra
tool calls. This design leaves one gate, two Executors, two session modes, and one path to the board for each kind of
agent.

## Users and Success Criteria

Users: a developer who runs Refract in Claude Code, and the Coordinator session.

1. No skill, tool, board key, or document mentions Rigor or workspace mode, except old CHANGELOG entries and archived plans.
2. A new Claude Code session gets the Coordinator context with no command.
3. Every teammate or sub-agent that the Coordinator launches for a phase appears on the board and the dashboard with no
   MCP call by the Coordinator, and its reply is stored as the `result` post.
4. A host job does not expire while its agent still works.
5. `server-rs/` is the only server. The black-box tests and the dashboard still pass on Linux, Windows, and macOS.
6. In a phase, a check that passed is not run again unless a later edit affects it. The full suite runs once, at the end.

## Constraints, Invariants, and Non-Goals

- Released databases are at schema 12, so workspace removal is a forward migration to schema 13 with a backup.
- Keep: board, claims, posts, checkpoints, waves, `review_of`, `from_job`, `refract ask`, `update-steps`, the session
  relay hooks, the pane, and the schema 12 session key.
- Tokens never appear in a prompt, a post, a log, or a tool response.
- Hooks never block a normal Claude Code action when Refract is off, disabled, or not used.
- Non-goals: live transcripts of host agents on the dashboard, new Executors, and the items of
  `docs/plans/post-rust-release` (Plan 2). Item I of that plan moves into this plan.

## Chosen Approach

### 1. Remove the Python server first

Every later server change is then made once.

- Delete `server/src/refract/**/*.py`, the Python unit tests that import it, and `.github/workflows/server.yml`.
- Keep `server/web/`, `server/README.md`, `server/CLI_ARGUMENTS.md`, `server/config.v4.toml`, and the black-box tests
  (`contract`, `e2e`, `golden`, `api`, and shared fixtures) in place. `server/pyproject.toml` becomes a test-only project.
- Before a unit test is deleted, check that a Rust test or a black-box test covers its behavior. Port the gaps.
- Move the committed dashboard bundle to `server-rs/crates/refract/dashboard/`, which the binary embeds.
- The version source moves from `server/pyproject.toml` to `server-rs/crates/refract/Cargo.toml`.
- The move from Python stays possible through the `v5.0.8` tag. `server/README.md` pins that tag in the command.

### 2. Remove workspace mode

Revert the design and the code of `faa6d30` (#67) by hand, because later commits and the Rust port build on it.

- Remove `board_handoffs`, `runner/workspaces`, `store/workspaces`, `checkpoint op=pull`, `source`, `from_phase`,
  `board_read` `workspaces` and `stale_pulls`, `refract board handoff | pull | diff`, `refract workspace prune`, the prune
  route, ERP `WAITING`, the board key `parallel`, `workspaces.md`, and `docs/plans/parallel-workspaces/`.
- Keep from the same commit: one session key for each phase that runs in a multi-phase wave, and the `:phase:` guard.
- Schema 13 drops `workspaces`, `pulls`, `jobs.workspace_root`, `checkpoints.source`, and `checkpoints.paths`. It maps the
  phase status `waiting` to `blocked` and `accepted` to `reviewing`, and the post kind `handoff` to `message`.
- The daemon does not delete `REFRACT_HOME/ws/`, because it can hold work that was never integrated. The CHANGELOG names it.

### 3. One gate

- **Direct work:** the Coordinator does the task itself, with no board and no checkpoint, then runs
  `verifying-before-completion`. It applies when the user asks for it, or when the task stays in one component, needs no
  design decision, and has no security, data-loss, migration, concurrency, or public-interface risk.
- **Full gate:** everything else. Plan, Execute, specification check, and independent quality review.
- After `writing-plans`, the user can turn off the quality review gate. The board key is `quality_review: "on" | "off"`, and
  a missing key reads as `on`. With `off`, Quality is `PASS_WITH_DEBT`, "Quality review disabled by the user", owner `user`.
- An existing board with `rigor: planned` reads as `off`. The value `reviewed` and its board without phases go away.
- Restore the SessionStart hook on `startup|resume|clear|compact`. It starts the daemon when it is down, gives the update
  notice, and injects a short context: the Coordinator role, the direct-work rule, and the skill to load for other work.
  The text has no emphasis wrapper. The hook does nothing when `REFRACT_DISABLE` or `REFRACT_JOB_ID` is set.
- `using-refract` holds the longer routing text and can be loaded by the model again.

### 4. Two session modes and two Executors

| Session | Behavior |
|---|---|
| `long-lived` (default) | One worker session across all phases. A new one starts only after a context overflow, a dead session, or in a multi-phase wave. |
| `auto` | The Coordinator decides at each job. It passes `fresh=true`, or launches a new host agent, and records the reason. |

`fresh` goes away. A board that still has it reads as `auto`.

| Executor | Implement | Review and advise |
|---|---|---|
| `hybrid` (default) | Host agent: a teammate when Agent Teams is available, else a sub-agent | External Refract job |
| `external` | External Refract job | External Refract job |

- Agent Teams is available when `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` in an interactive session. The Coordinator then
  passes `name` on the Agent call. Otherwise it passes no name and continues the sub-agent by its agent ID.
- `subagent` and `inline` go away. A board that has one of them reads as `hybrid`.
- Fallback: with no host agent tool, `hybrid` becomes `external`. With no external worker, `external` becomes `hybrid`. With no
  external reviewer, a new read-only `refract:reviewer` host agent reviews.

### 5. Host agents reach the board through hooks

One plugin script, `refract-host-job.py`, handles `PreToolUse` for `Agent` and `SendMessage`, and `SubagentStop`. The Coordinator writes one marker line in the launch prompt
or in the `SendMessage` text: `[refract-job plan=<slug> phase=<N> role=worker]`.

```text
Coordinator        Claude Code hooks             Refract daemon            Host agent
Agent(marker) ---> PreToolUse  --- open -------> host job running
                   marker -> "Refract job ID" ------------------------->  starts
                                                 <-- board, ask, steps --  refract ... --job <id>
                                                 lease follows transcript activity
                   SubagentStop <----------------------------------------  final reply
                   reads job ID and reply - close -> succeeded, result post
```

- **Open.** `PreToolUse` on `Agent` and `SendMessage` finds the marker, calls the new loopback route `POST /host-jobs/open` with
  the daemon token, and replaces the marker with the job ID through `updatedInput`. Without a marker it does nothing. When
  the open call fails, it denies the call and gives the reason, so no unregistered phase agent starts.
- **Name.** The job `agent` is the teammate name, or `worker-subagent` for a sub-agent. `profile` is `host`. The new column
  `jobs.role` (`worker` or `review`) keeps `role:worker` mentions, `review_of`, and the filters correct.
- **Close.** `SubagentStop` fires for a sub-agent and for each turn of a teammate. It takes the last job ID from the prompt
  and message entries of the agent transcript, never from a tool result, and calls `POST /host-jobs/close` with the final
  reply and the resolved model. The Coordinator then reads the reply with `wait`, because a teammate message arrives only
  when the turn of the Coordinator ends. A stop without an ERP or review block leaves the job
  running, because a teammate also goes idle while it waits for an answer.
- **Lease.** The hook sends the session transcript path at open. Before a lease ends, the daemon reads only the modification
  times of that session's sub-agent transcripts, and renews the lease when one changed.
- **Phase row.** The server writes `impl_job` or `fix_jobs` at open, so the Coordinator records nothing.
- **Cancel.** `cancel` accepts a host job and closes it as `cancelled`. Its response tells the Coordinator to stop the agent.
- `open_host_job` and `close_host_job` go away. The tool count goes from 12 to 10.

### 6. Skills and sub-agents for Opus 5.6

Sources: "Prompting Claude Opus 5.6" and the `prompt-audit` procedure. The audit runs after sections 1 to 5, on the text
that remains. It removes duplicated rules, emphasis boosters, and step scripts that the model does not need. It keeps safety
rules, contracts, and text that a test pins for a reason.

Rules that every skill, the worker contract, and the reviewer follow:

1. After an edit, run the tests of the changed part once. Run the full suite once, at the end of the plan.
2. Do not run a passing check again unless a later edit affects it. Do not measure your own performance.
3. Write an out-of-scope finding as a `note`. Do not fix it.
4. Investigate a complex bug or a high-risk change to its root cause before the edit.

Result for the gates: `PLAN.md` phases keep `Worker Checks`. The full suite moves from each phase to one plan field,
`Final Checks`. The Coordinator accepts the worker's recorded command, exit code, and counts when the candidate diff shows no
later edit. It runs a phase check itself only when that evidence is missing or does not agree with the diff. The user chose
this rule on 2026-12-25.

### Rejected alternatives

- Explicit host job tools with a longer lease: the Coordinator can still forget the call, and long builds still expire.
- Registering every sub-agent: scouts and unrelated agents would fill the board.
- Matching an agent to its job by start order: two parallel launches of one agent type are ambiguous.
- `git revert` of #67: it does not touch the Rust port, and it would restore schema 10.

## Errors and Edge Cases

| Case | Behavior |
|---|---|
| Daemon down at launch | The hook denies the marked launch: "Start `refract serve`". Unmarked agents start as usual. |
| Two agents launch at once | Each prompt gets its own job ID before launch, so no matching is needed. |
| Agent stops without an ERP block | The job stays `running`. The Coordinator asks for the block with `SendMessage` and no marker. |
| Report delivered through `SubagentHandback` | The close step takes that report from the transcript. |
| Host session ends | The lease ends the job as `interrupted`. The resume table applies. |
| A post or file contains a marker | Only `tool_input` of `Agent` and `SendMessage` from the main session is read. Calls with an `agent_id` are ignored. |

## Migration

Next version: 6.0.0, because MCP tools, CLI commands, board keys, and a post kind go away. Schema 12 to 13 runs in place with
`refract.db.12.bak`. Finish or close active `workspaces` boards before the update.

## Testing

- Hook script: contract tests with recorded hook payloads, against a real daemon.
- Rust: migration from a schema 12 fixture, host routes, lease renewal, role filters, and cancel.
- Black-box: the board, checkpoint, and tool-surface tests. Dashboard: vitest, bundle check, and e2e.
- One manual interactive run with a teammate and with a sub-agent before release.

## Risks and Open Questions

**Verified by a probe on Claude Code 2.1.358 (print mode):** `PreToolUse` `updatedInput` changes the agent prompt;
`SubagentStart` fires at launch and at a `SendMessage` resume; `SubagentStop` gives `last_assistant_message`,
`agent_transcript_path`, and the resolved model.

**Verified by probes on 2026-12-26 (print mode and an interactive teammate):**
1. `updatedInput` changes the text of `SendMessage`, and it works without `permissionDecision`, so the hook approves nothing.
2. An in-process teammate fires `SubagentStart` at launch and at each message that it takes, and `SubagentStop` and then
   `TeammateIdle` at the end of each turn. `TeammateIdle` has no reply and no transcript path, so the hook does not use it.
3. In these events, `agent_type` is the teammate name, not `refract:worker`. `agent_id` is `a<name>-<hash>`.
4. A `SendMessage` call by the teammate also fires `PreToolUse`, with an `agent_id`. The hook ignores it.
5. A message to a busy teammate waits in its inbox. The stop of the earlier turn then still finds the earlier job ID.
6. An agent distrusts text that a hook adds without a source. The replacement is one plain line: `Refract job ID: <id>`.

Agent Teams is experimental and can change.

Risk: evidence from the worker is weaker than a run by the Coordinator. The one full run at the end covers it.
