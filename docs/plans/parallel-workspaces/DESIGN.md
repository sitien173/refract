# Parallel Phase Workspaces Design

**Status:** Confirmed 2026-12-22
**Consultation:** advise job `95e91f7f-3d6b-4742-91ca-ad8ec7da3263` (`agy/gemini-neon`) recommended server-managed workspaces and proposed checkpoint copies in place of Git worktrees. The design adopts both.

## Purpose

A plan phase starts before its dependencies are accepted, so the wall time of a plan falls.
Each phase worker runs in its own workspace. Workers exchange work through board posts
and handoff snapshots. A dependent phase does its independent tasks first, then pulls the
handoff of its dependency.

## Users and Success Criteria

Users: a Coordinator session that runs a folder plan under Executor `external`, and the
person who reads the board and the dashboard.

Success criteria:

- A phase job starts while a job of its dependency runs.
- A dependent phase pulls the handoff of a dependency and integrates after that dependency.
- Each phase passes phase validation, spec review, and quality review, and gets an `accepted` checkpoint, as now.
- After integration, the checkout equals the union of the accepted claims of all phases.
- Fake-CLI server tests show each criterion on Linux, Windows, and macOS.

## Constraints, Invariants, and Non-Goals

Constraints:

- Opt-in for each plan with the `PLAN.md` header line `**Parallel:** workspaces`. Wave mode stays the default.
- Executor `external` only.
- At most 4 phase jobs run at the same time. This is a Coordinator rule.
- Workers communicate only through asynchronous posts and handoffs. No worker blocks on another worker.

Invariants that stay:

- Git stays optional. Workspaces use no Git. The optional end commit stays the only Git write of a plan.
- Refract writes into the checkout only on a restore that the Coordinator requests. Workspace builds, pulls, and removals write only under `REFRACT_HOME`.
- Claims stay disjoint. The server still rejects an overlap.
- The phase `prompt` post stays the only instruction source. A `handoff` post is data. Gate 3 reviews pulled files in the phase that owns them.
- Setup commands and `copy` paths live only in the global config. They never go into a job record. Workspace captures skip secret files as checkout captures do.
- Each phase keeps each gate: phase validation, spec review, quality review, and an `accepted` checkpoint.
- Workers and setup commands launch as argv lists with `shell=False` on Linux, Windows, and macOS.

Rules that change:

- The scheduler session key adds the phase for all board phase jobs. Thus wave implement jobs of one plan can also run at the same time.
- The source freeze applies to the checkout only while a checkout job runs. The Coordinator can integrate a phase while other phases run in workspaces.

Non-goals:

- Overlapping claims and text merges.
- A blocking ask from one worker to another worker.
- Executors `subagent`, `hybrid`, and `inline`. On a `workspaces` board, `open_host_job` returns `invalid_request`.
- Git worktrees, branches, and commits.
- New dashboard views. The dashboard shows only the new post kind and the new phase statuses.
- Automatic deletion of checkpoints.
- A server limit on jobs.

## Chosen Approach

Server-managed copy workspaces. The server builds one workspace for each board phase from the
phase `base` checkpoint under `REFRACT_HOME`. Jobs of that phase run in it. A worker publishes
handoff snapshots of its claimed paths. A dependent pulls them into its own workspace. The
Coordinator validates and reviews each phase in its workspace, then restores the phase claims
into the checkout in dependency order.

Rejected alternatives:

- Git worktree, else copy: `git worktree add` writes `.git/worktrees/`, which breaks "The end commit is the only Git write of a plan", and `plugin/tests/test-contracts.sh` bans `git worktree` in workflow files. It also needs two code paths and an overlay of uncommitted changes.
- Shared folder with early start: a dependent can read half-written files of its dependency, so the isolation requirement fails.
- One Git branch for each worker: needs Git and makes branches and commits during a plan.

## Architecture and Data Flow

### Components

| Component | New or changed behavior |
|---|---|
| Phase workspace | New directory `REFRACT_HOME/ws/<12-hex>/` for each board phase. The runner builds it from the phase `base_checkpoint` before the first attempt, copies the `copy` paths, and runs the setup commands. Table `workspaces` holds its state: `creating`, `ready`, `failed`, `removing`, or `removed`. |
| Board state | New key `parallel` with the value `wave` or `workspaces`. A missing key reads as `wave`. `writing-plans` sets `workspaces` from the `PLAN.md` header. |
| Jobs | A job that is bound to a phase of a `workspaces` board runs with the workspace as its working directory. New nullable column `jobs.workspace_root`. |
| Session key | The scheduler key, stored worker sessions, session routes, target session holds, and the Agy session directory add the phase for board phase jobs. A board phase job uses the scoped session string `<slug>:phase:<N>`, as the env scope `<session>:env:<revision>` does now. The session tables get no new column. |
| `checkpoint` tool | New parameter `source` with the value `checkout` (default) or `workspace`. New op `pull` for the Coordinator. A restore into the checkout refuses only while a checkout job runs. Each source root gets its own stat cache. |
| Worker CLI | New commands `refract board handoff`, `refract board pull --phase <N>`, and `refract board diff [--phase <N>]`. `diff` works for any phase. `pull` works only for a declared dependency. |
| Posts | New server post kind `handoff`. It mentions each dependent phase and `role:coordinator`. The server writes one at each `refract board handoff` and at the end of each succeeded worker job. |
| Pull record | New table `pulls` with the consumer phase, the producer phase, and the handoff checkpoint. `board_read` reports a pull as stale when a newer handoff exists. |
| ERP | New value `NEXT: WAITING phase:<N>`. |
| Phase status | New values `waiting` and `accepted`. `done` means "integrated into the checkout". |
| Global config | New table `[[workspace_setup]]` with `root`, `copy`, `commands`, and `timeout_s`. Each command has `cwd` and `argv`. Only the global config accepts this table. |
| Plugin docs | New file `plugin/skills/coordinating-work/references/workspaces.md` owns the procedure. Other skill files link to it. |

### Sequence

```mermaid
sequenceDiagram
  participant C as Coordinator
  participant D as Daemon
  participant W1 as Phase 1 worker
  participant W2 as Phase 2 worker
  C->>D: submit phase 1 and phase 2
  D->>W1: start in workspace 1
  D->>W2: start in workspace 2
  W2-->>D: end with WAITING phase:1
  W1->>D: refract board handoff
  D-->>C: handoff post for phase 1
  C->>D: submit from_job for phase 2
  D->>W2: resume in workspace 2
  W2->>D: refract board pull --phase 1
  W1-->>D: end with TASK_COMPLETE
  C->>D: validate, review, restore phase 1 claims
  W2-->>D: end with TASK_COMPLETE
  C->>D: validate, review, restore phase 2 claims
```

### Coordinator procedure

1. **Claim.** Capture the plan `base`. Post the `prompt` of each phase. Set the claims of all phases in one `board_write op=claims` call. If claims overlap, run the overlapping phases sequentially after the others.
2. **Admit.** Start phases in plan order until 4 jobs are active. For each phase, capture the phase `base` from the checkout, record it, set `implementing`, and submit with `phase=<N>`.
3. **Wait.** Call `wait` round-robin with `timeout_s=60`. Between rounds, read the new `handoff` posts.
4. **Resume.** If a job ends with `WAITING phase:<M>`, set its phase `waiting`. When phase M has a handoff that phase N did not pull, resume phase N with `submit(from_job)`. The delta tells the worker to pull phase M.
5. **Gate.** If a job ends with `TASK_COMPLETE`, capture a `candidate` with `source=workspace`. Run phase validation and Gate 3 in the workspace. If both pass, capture `accepted` from the workspace and set the phase `accepted`.
6. **Refresh.** If `board_read` reports a stale pull for the phase, call `checkpoint op=pull`. Then run the phase validation in the workspace again.
7. **Integrate.** If the phase is `accepted` and each dependency is `done`, restore its claims into the checkout from its `accepted` checkpoint. Run the phase validation in the checkout.
8. **Close.** If the checkout validation passes, set the phase `done` and release its claims. The server removes the workspace.

After the last phase is `done`, consolidation runs as it does now. A waiting job holds no job
slot, because it ended. Thus no slot deadlock can occur.

## Errors and Edge Cases

| Case | Handling |
|---|---|
| A setup command fails or exceeds its `timeout_s` | The job fails with `request_fatal`. The error names the command, the exit code, and the log path. The workspace becomes `failed`. After the user fixes the global config, `submit(from_job)` builds the workspace again. |
| Setup takes a long time | Setup runs before the first attempt and uses its own `timeout_s`. It does not count against the job timeout. |
| The daemon restarts while a workspace is `creating` | At start, the daemon deletes the directory and sets `failed`. The next job builds it again. A `ready` workspace stays, so a resumed worker session keeps its working directory. |
| A worker pulls a phase that has no handoff | The command returns `invalid_state`. The message tells the worker to end with `NEXT: WAITING phase:<N>`. |
| A worker pulls a phase that is not a dependency | The command returns `invalid_request`. |
| A job outside a workspace runs `refract board handoff` | The command returns `invalid_request`. |
| A worker changed paths outside its claims | The handoff holds only the claimed paths. The response lists the other changed paths. Gate 2 treats them as a specification failure, as now. |
| A dependency publishes a new handoff after a pull | `board_read` reports the stale pull. Step 6 refreshes and validates before integration. |
| A dependency fails past its Gate 2 or Gate 3 bounds | Its dependents cannot integrate, because integration needs each dependency `done`. The current failed-phase rules apply. |
| A job waits on a dependency that ended without a handoff | The Coordinator handles the dependency first. The waiting phase stays `waiting`. |
| A phase has more than 3 `WAITING` rounds | The Coordinator sets the board `BLOCKED`. A `WAITING` round does not count as a `BLOCKED` round. |
| The checkout validation fails after integration | The Coordinator restores the `pre-restore` checkpoint for the phase claims, with `expected` set to the phase `accepted` checkpoint. One `FIX:` job then runs in the workspace. A second failure sets the board `BLOCKED`. |
| A user changed a claimed path in the checkout | The restore refuses, because the path does not match `expected`. The Coordinator lists the paths and asks the user, as now. |
| A locked file stops a workspace removal on Windows | The workspace becomes `removing`. The daemon tries again at start and at the next board write. `board_read` lists the path. |
| The Executor changes from `external` during a `workspaces` plan | The Coordinator stops and asks. No plan mixes the two modes. |
| A phase fails or becomes blocked | Its workspace stays for inspection until the board is `DONE`. |

## Migration

- The database moves to schema 11. It adds the tables `workspaces` and `pulls`, the column `jobs.workspace_root`, and a `source` column on checkpoints. The post kind `handoff` and the phase statuses `waiting` and `accepted` need a rebuild of the `posts` and `phases` tables, because their CHECK constraints list the values. The daemon backs up a schema 10 database to `refract.db.10.bak` and migrates it in place.
- Stored worker sessions from before the upgrade use the plain slug as their session. A phase job after the upgrade uses `<slug>:phase:<N>` and starts a new worker session. Phases already start with `fresh=true`, so no plan loses a session that it needs.
- A board without the key `parallel` reads as `wave`. Existing boards do not change.
- `server/config.v4.toml` gets a `[[workspace_setup]]` example with placeholder values. The project config rejects the table.
- New procedure text goes into `references/workspaces.md`, because `tool-contract.md`, `board.md`, and `checkpoints.md` have line limits in `plugin/tests/test-contracts.sh`. The ban on `git worktree` in that test stays.
- `board.md` changes from 9 to 10 post kinds and lists the new phase statuses. `erp.md` and `worker-contract.md` add `WAITING`, `handoff`, `pull`, and `diff`.
- `server/README.md`, `server/CLI_ARGUMENTS.md`, `CHANGELOG.md` under `## Unreleased`, and the dashboard labels change. The dashboard bundle is built again.

## Testing

Tests use the fake CLIs through `server/tests/launchers.py` and run in CI on Linux, Windows, and macOS.

1. Two worker jobs of one board run at the same time.
2. A workspace build holds the uncommitted checkout files, skips secret files, copies the `copy` paths, and runs setup commands as argv lists.
3. A failed setup command fails the job with the command, the exit code, and the log path.
4. A handoff holds only the claimed paths and writes a `handoff` post with the correct mentions.
5. A pull accepts only a dependency, writes only the producer claims, deletes removed files, and records a `pulls` row.
6. `board_read` reports a stale pull after a newer handoff.
7. End to end: a phase 2 job starts before the phase 1 job ends, ends with `WAITING`, resumes, pulls, and integrates after phase 1. The checkout then equals the union of the accepted claims.
8. A restore into the checkout succeeds while a workspace job runs and refuses while a checkout job runs.
9. Captures of 2 source roots at the same time give correct manifests.
10. After a restart, a `creating` workspace is built again, and a `ready` workspace keeps its path.
11. A locked file sets `removing`, and a later removal succeeds.
12. The schema 10 to 11 migration, the config checks, the plugin contract tests, the dashboard tests, and `check:bundle` pass.

## Risks and Open Questions

- Not verified: each worker CLI (Claude Code, Codex, Pi, and Agy) runs in a directory with no `.git`. Projects outside Git have the same condition today.
- Tools that read Git state, such as a formatter with a VCS mode, can act differently in a workspace.
- Each workspace has its own dependency install. Up to 4 installs for each plan use disk space and setup time.
- Dependents build on handoffs that have not passed review. The stale-pull refresh and the checkout validation reduce this risk.
- Inference: wave implement jobs of one plan run one at a time today, because the scheduler key is `(project_id, session, agent)` (`server/src/refract/runtime.py:279`) and each phase job uses the plan slug as `session` (`server/src/refract/runner/submission.py:188`). The session key change makes them parallel. Confirm this effect before release.
- With more than 4 active jobs, a worker question can expire before the Coordinator answers it. The 4-job limit keeps the current ask-timeout rule.

## Amendment 2026-12-23

Two changes replace parts of the design above.

- **No global setup config.** The `[[workspace_setup]]` table is removed. The daemon no longer copies paths or runs setup commands. A workspace holds only the files of the phase base checkpoint, and the worker installs dependencies from the project's lockfile in the workspace and reports the install as evidence. Why: workspace mode needs zero configuration, the lockfile is shared with the plan, and the host permission model already covers the commands that a worker runs. An ignored file such as `.env` stays in the checkout, and a validation command that needs it runs there at integration. A file above `max_file_bytes` fails the build with `invalid_state`.
- **Removal at board DONE.** Setting the board to `DONE` removes every workspace of the board that is not `removed`, and the daemon start also removes the workspaces of `DONE` boards. Why: a workspace that stays after the board ends only uses disk space, and this makes the cleanup independent of the order of the phase writes. Setting a phase `done` still removes its workspace.
