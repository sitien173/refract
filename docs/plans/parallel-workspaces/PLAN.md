# Parallel Phase Workspaces Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `parallel-workspaces`
**Commit:** `feat(board): run dependent phases early in isolated workspaces`

## Outcome & Scope

A plan with `**Parallel:** workspaces` runs each phase worker in its own copy workspace under
`REFRACT_HOME`. A dependent phase starts before its dependency is accepted, pulls handoff
snapshots of its dependencies, and integrates into the checkout in dependency order through a
Coordinator restore.

Preserved invariants: Git stays optional and the end commit stays the only Git write of a plan.
Refract writes into the checkout only on a Coordinator restore. Claims stay disjoint. The phase
`prompt` post stays the only instruction source. Workers and setup commands launch as argv lists
with `shell=False`. Wave mode stays the default. Every change works on Linux, Windows, and macOS.

Out of scope: overlapping claims, text merges, a blocking worker-to-worker ask, Executors other
than `external`, Git worktrees, branches, and commits, new dashboard views, and a server job limit.

All commands run from the repository root in Git Bash. The dashboard commands put Node
`24.18.0` from `/c/nvm4w/nodejs` first in `PATH`. The plugin contract tests run in WSL
Ubuntu, because Windows Python cannot start `/bin/sh`.

## Baseline Evidence

Plan `base` on 2026-12-22, Python 3.14 in `server/.venv`, Node `v24.18.0`, pnpm `11.22.0`:

- `cd server && uv run pytest -n auto -q`: fails. "3 failed, 3325 passed, 11 skipped, 19 warnings, 16 errors in 607.77s". The 16 errors are `tests/contract/` tests whose daemon did not start. The failures are `tests/test_execution.py::test_execution_all_provider_fixtures_persistence_and_authoritative_results`, `tests/test_execution.py::test_alternating_text_and_reasoning_keep_order_without_flushing_on_telemetry`, and `tests/test_smoke.py::test_driver_threading_cancel_reaches_worker_child`. A rerun of only these 19 tests gave "1 failed, 18 passed". `test_driver_threading_cancel_reaches_worker_child` fails alone every time at `tests\test_smoke.py:652` (`assert _process_gone(pid)`). Phase 1 repairs both groups.
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`: passes, "contract tests passed". WSL has no `claude` CLI, so `claude plugin validate` and `claude plugin test` do not run.
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`: passes. typecheck exit 0, Biome "Checked 120 files" with 1 info, Vitest "Tests 624 passed (624)", "Dashboard bundle is current (3 files)."
- `pnpm run e2e` was not run at base and is not a check of this plan.

### Phase 1: Repair the server test baseline

**Phase Request:** Make `cd server && uv run pytest -n auto -q` pass on this Windows machine. Two groups fail at base. First, `tests/test_smoke.py::test_driver_threading_cancel_reaches_worker_child` fails every time: after a cancel, the worker child process is still alive 5 seconds later. Second, 16 contract tests in `tests/contract/` error because their daemon does not start within the 15-second limit of `ContractDaemon.start` (`server/tests/contract/conftest.py`), and 2 tests in `tests/test_execution.py` fail. These 18 tests pass when they run alone, so they fail only under the load of 8 xdist workers. Find the root cause of each group before any change. A fix in product code must fix the cause, not the symptom. A test change must keep the behavior that the test checks.
**Goal:** The full server suite passes at the plan base on this machine.
**Depends on:** none
**Invariants & Boundaries:** Keep the cancel guarantee: a cancelled job ends its whole worker process tree on every OS. Do not skip, deselect, or mark any test as flaky. Do not raise a timeout without evidence that load alone causes the failure. Do not change Python or tool versions.
**Files:**
- Modify: `server/src/refract/runner/processes.py`
- Modify: `server/src/refract/runner/drivers.py`
- Modify: `server/tests/test_smoke.py`
- Modify: `server/tests/contract/conftest.py`
- Modify: `server/tests/test_execution.py`
- Modify: `server/tests/test_agy_catalog.py`
- Modify: `server/tests/contract/test_security.py`
- Modify: `server/tests/test_watch.py`
- Modify: `server/tests/test_session_hooks.py`
**Tasks:**
1. Reproduce `test_driver_threading_cancel_reaches_worker_child` alone, trace why the child of the stub `claude` launcher outlives the cancel, and fix the cause in the cancel path. Add or keep a test that fails before the fix.
2. Reproduce the contract daemon start failures under `-n auto`, find why the daemon does not start in time, and fix the cause.
3. Reproduce the 2 `tests/test_execution.py` failures under `-n auto`, find the cause, and fix it.
**Acceptance Criteria:**
- `test_driver_threading_cancel_reaches_worker_child` passes 3 times in a row alone.
- `cd server && uv run pytest -n auto -q` exits 0.
- The notes of each task name the root cause with evidence.
**Reviewer Checklist:**
- Each fix changes the cause that the notes name, not only a timeout or an assertion.
- The cancel path still ends the process tree on Linux and macOS.
- No test is skipped, deselected, or weakened.
**Worker Checks:**
- `cd server && uv run pytest -q tests/test_smoke.py tests/test_execution.py tests/contract`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 2: Store schema 11 for workspaces, pulls, and handoffs

**Phase Request:** Move the database to schema 11. Add the table `workspaces` (`id`, `board_id`, `phase`, `root`, `base_checkpoint`, `state` in `creating`, `ready`, `failed`, `removing`, `removed`, `created_at`, `updated_at`, unique on `board_id` and `phase`), the table `pulls` (`board_id`, `consumer_phase`, `producer_phase`, `checkpoint_id`, `created_at`), the nullable column `jobs.workspace_root`, and the column `checkpoints.source` with the value `checkout` (default) or `workspace`. Add the post kind `handoff` and the phase statuses `waiting` and `accepted`. Their CHECK constraints need a rebuild of the `posts` and `phases` tables, as `server/src/refract/store/schema_v9.py` rebuilds tables for schema 9. The daemon backs up a schema 10 database to `refract.db.10.bak` and migrates it in place in one transaction. Add store accessors for workspaces and pulls, and a stale pull query: a pull is stale when a newer checkpoint with label `handoff` exists for its producer phase.
**Goal:** The store can record workspaces, pulls, handoff posts, and the new phase statuses.
**Depends on:** Phase 1
**Invariants & Boundaries:** Keep every existing row and column through the migration. Freeze the schema 10 DDL that older migrations use. No runtime, API, or CLI behavior changes in this phase.
**Files:**
- Create: `server/src/refract/store/schema_v11.py`
- Create: `server/src/refract/store/workspaces.py`
- Create: `server/tests/store/test_workspaces_store.py`
- Modify: `server/src/refract/store/schema.py`
- Modify: `server/src/refract/store/board_schema.py`
- Modify: `server/src/refract/store/boards.py`
- Modify: `server/src/refract/store/database.py`
- Modify: `server/src/refract/store/database_boards.py`
- Modify: `server/tests/test_database.py`
- Modify: `server/src/refract/store/board_views.py`
- Modify: `server/src/refract/api/mcp/board.py`
- Modify: `server/tests/store/test_schema.py`
- Modify: `server/tests/test_storage_v3.py`
- Modify: `server/tests/contract/test_transcript.py`
**Interfaces:**
- Creates: `server/src/refract/store/workspaces.py`: `WorkspaceState = Literal["creating", "ready", "failed", "removing", "removed"]`
- Creates: `server/src/refract/store/workspaces.py`: `@dataclass(frozen=True) class WorkspaceView` with `id: str`, `board_id: str`, `phase: int`, `root: str`, `base_checkpoint: str`, `state: WorkspaceState`, `created_at: str`, `updated_at: str`
- Creates: `server/src/refract/store/workspaces.py`: `@dataclass(frozen=True) class StalePull` with `consumer_phase: int`, `producer_phase: int`, `pulled_checkpoint: str`, `latest_handoff: str`
- Creates: `Database.create_workspace(self, board_id: str, phase: int, root: str, base_checkpoint: str) -> WorkspaceView`
- Creates: `Database.workspace(self, board_id: str, phase: int) -> WorkspaceView | None`
- Creates: `Database.workspaces(self, state: WorkspaceState | None = None) -> list[WorkspaceView]`
- Creates: `Database.set_workspace_state(self, workspace_id: str, state: WorkspaceState) -> None`
- Creates: `Database.add_pull(self, board_id: str, consumer_phase: int, producer_phase: int, checkpoint_id: str) -> None`
- Creates: `Database.stale_pulls(self, board_id: str) -> list[StalePull]`
- Changes: `Database.add_checkpoint(..., source: Literal["checkout", "workspace"] = "checkout")`
**Tasks:**
1. Write the schema 11 DDL, the post kind `handoff`, the phase statuses `waiting` and `accepted`, and the schema 10 to 11 migration with its backup. Test a fresh database and a migrated schema 10 database with rows.
2. Add `WorkspaceView`, `StalePull`, and the workspace and pull accessors with tests.
3. Add `source` to `add_checkpoint` and to the checkpoint view, and test the stale pull query.
**Acceptance Criteria:**
- A new database has `user_version` 11 and the new tables and columns.
- A schema 10 database with jobs, boards, phases, posts, and checkpoints migrates to 11 with every row kept and a `refract.db.10.bak` backup.
- A `handoff` post and the phase statuses `waiting` and `accepted` pass the CHECK constraints.
- `stale_pulls` returns a pull only when a newer `handoff` checkpoint exists for its producer phase.
**Reviewer Checklist:**
- The migration runs in one transaction and rolls back on error.
- Older migrations still use frozen DDL.
- Foreign keys and indexes match the existing board tables.
**Worker Checks:**
- `cd server && uv run pytest -q tests/test_database.py tests/store`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 3: Phase-scoped worker sessions

**Phase Request:** Two worker jobs of one plan must run at the same time. Today the scheduler key is `(project_id, session, agent)` (`server/src/refract/runtime.py:279`) and every board phase job uses the plan slug as `session`. For a job with a board phase, use the scoped session string `<slug>:phase:<N>` for the scheduler key, `TargetPool.hold_session`, the stored worker session, the session route, and the Agy session directory. Build the string in one helper. The job row keeps `session` equal to the slug, so board binding and `submit` validation do not change. The existing env scope `<session>:env:<revision>` applies on top of the phase scope.
**Goal:** Board phase jobs of one plan run concurrently and keep separate worker sessions.
**Depends on:** Phase 1
**Invariants & Boundaries:** Jobs without a phase keep their current keys. Two jobs of the same phase, session, and agent still run one at a time. No schema change.
**Files:**
- Create: `server/src/refract/runner/session_scope.py`
- Create: `server/tests/runner/test_phase_sessions.py`
- Modify: `server/src/refract/runtime.py`
- Modify: `server/src/refract/runner/jobs.py`
- Modify: `server/src/refract/runner/attempts.py`
- Modify: `server/src/refract/store/jobs.py`
- Modify: `server/src/refract/store/sessions.py`
- Modify: `server/src/refract/runner/submission.py`
- Create: `server/tests/runner/test_session_names.py`
**Interfaces:**
- Creates: `server/src/refract/runner/session_scope.py`: `def phase_session(session: str, phase: int | None) -> str`
**Tasks:**
1. Add `phase_session` and use it for the scheduler key in `Runtime._enqueue_record` and for `hold_session` in `JobRunner.run`.
2. Use it for the stored session, the session route, and the Agy session directory in `server/src/refract/runner/attempts.py`.
3. Test with fake CLIs that phase 1 and phase 2 worker jobs of one board run at the same time, and that 2 jobs of one phase still run one at a time.
**Acceptance Criteria:**
- Two `worker` jobs bound to phases 1 and 2 of one board are both `running` at the same time.
- A resumed phase job reuses the worker session of its own phase, not of another phase.
- Jobs without a phase use the same keys as before.
**Reviewer Checklist:**
- Every place that keys a session by `(project, session, agent)` uses the helper for board phase jobs.
- The env scope still applies.
**Worker Checks:**
- `cd server && uv run pytest -q tests/runner/test_phase_sessions.py tests/test_scheduler.py tests/test_runtime.py`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 4: Checkpoint sources, materialize, and pull

**Phase Request:** Let checkpoints work on a workspace root as well as the checkout. Give each source root its own stat cache file, because concurrent captures of 2 roots now share `stat-cache.json` in one store. Add `materialize`, which writes every entry of a manifest into an empty directory, and `pull_paths`, which makes the given paths of a root match a manifest, including deletes. Extend the MCP `checkpoint` tool with `source` (`checkout` or `workspace`, default `checkout`) for `capture`, and a new op `pull` with `phase` (consumer) and `from_phase` (producer) that writes the claimed paths of the producer from its latest `handoff` checkpoint into the consumer workspace and records a pull. A workspace source needs the workspace row of that phase from Phase 2. Scope the restore guard: a restore into the checkout refuses only while a job without `workspace_root` is queued or running.
**Goal:** The Coordinator can capture from a workspace, pull between workspaces, and integrate while workspace jobs run.
**Depends on:** Phase 2, Phase 3
**Invariants & Boundaries:** `capture`, `diff`, and `restore` on the checkout keep their behavior and output. Secret files stay out of every capture. `pull_paths` writes only under the workspace root.
**Files:**
- Create: `server/tests/test_checkpoint_sources.py`
- Modify: `server/src/refract/checkpoints.py`
- Modify: `server/src/refract/api/mcp/board.py`
- Modify: `server/src/refract/runtime.py`
- Modify: `server/src/refract/store/jobs.py`
- Modify: `server/tests/test_checkpoints.py`
- Modify: `server/tests/test_mcp_schema_contract.py`
- Create: `server/src/refract/api/mcp/board_checkpoint.py`
- Modify: `server/tests/test_server.py`
- Modify: `server/src/refract/store/database.py`
**Interfaces:**
- Uses: `Database.workspace`, `Database.add_pull`, `Database.add_checkpoint(..., source=...)` from Phase 2
- Creates: `server/src/refract/checkpoints.py`: `def materialize(store: Path, manifest_sha: str, dest: Path) -> int`
- Creates: `server/src/refract/checkpoints.py`: `def pull_paths(store: Path, root: Path, manifest_sha: str, paths: Sequence[str]) -> list[str]`
- Changes: `server/src/refract/checkpoints.py`: `def capture(root: Path, store: Path, policy: CheckpointPolicy, *, use_cache: bool = True, cache_name: str = "stat-cache.json") -> Capture`
- Changes: MCP `checkpoint` adds `source: Literal["checkout", "workspace"] = "checkout"`, `from_phase: int | None = None`, and op `pull`
**Tasks:**
1. Add per-root stat cache names, `materialize`, and `pull_paths` with tests, including 2 concurrent captures of 2 roots.
2. Add `source` and op `pull` to the MCP `checkpoint` tool with tests for a missing workspace, a producer that is not a dependency, and a producer with no handoff.
3. Scope the restore guard to checkout jobs, with tests for both cases.
**Acceptance Criteria:**
- Captures of 2 roots at the same time give manifests that match each root.
- `materialize` gives a directory whose capture equals the source manifest.
- `checkpoint op=pull` writes only the producer claims, deletes paths that the handoff removed, and records a pull.
- A restore into the checkout succeeds while a workspace job runs and refuses while a checkout job runs.
**Reviewer Checklist:**
- No write leaves the target root, also for links and junctions.
- The MCP schema contract test lists the new parameters.
**Worker Checks:**
- `cd server && uv run pytest -q tests/test_checkpoints.py tests/test_checkpoint_sources.py tests/test_mcp_schema_contract.py`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 5: Global workspace setup config

**Phase Request:** Add the global config table `[[workspace_setup]]` with `root` (project root), `copy` (project-relative paths to copy from the checkout into each workspace, such as `.env`), `commands` (each with `cwd`, project-relative, and `argv`, a non-empty list of strings), and `timeout_s` (positive integer, default 900). Only the global config accepts it. The project config `<repo>/.refract/config.toml` must reject it. Load it into `DaemonConfig.workspace_setup`. Add an example with placeholder values to `server/config.v4.toml`.
**Goal:** The daemon knows the setup steps for each project workspace from the global config only.
**Depends on:** Phase 1
**Invariants & Boundaries:** Existing config files load unchanged. Values in `server/config.v4.toml` stay placeholders. A `copy` or `cwd` path cannot leave the project.
**Files:**
- Modify: `server/src/refract/config/models.py`
- Create: `server/src/refract/config/workspace_setup.py`
- Modify: `server/src/refract/config/load.py`
- Modify: `server/config.v4.toml`
- Modify: `server/tests/test_config_v4.py`
- Modify: `server/tests/test_config.py`
**Interfaces:**
- Creates: `server/src/refract/config/models.py`: `@dataclass(slots=True, frozen=True) class SetupCommand` with `cwd: str` and `argv: tuple[str, ...]`
- Creates: `server/src/refract/config/models.py`: `@dataclass(slots=True, frozen=True) class WorkspaceSetup` with `root: str`, `copy: tuple[str, ...]`, `commands: tuple[SetupCommand, ...]`, `timeout_s: int`
- Changes: `DaemonConfig.workspace_setup: tuple[WorkspaceSetup, ...] = ()`
**Tasks:**
1. Add `WorkspaceSetupFile` to `ConfigFile`, the dataclasses, and the load step, with tests for valid input, an empty `argv`, an absolute or escaping `copy` or `cwd` path, and a project config that names the table.
2. Add the example to `server/config.v4.toml` and keep its load test passing.
**Acceptance Criteria:**
- A global config with `[[workspace_setup]]` loads into `DaemonConfig.workspace_setup`.
- A project config with `[[workspace_setup]]` fails to load with a clear error.
- `server/config.v4.toml` loads and uses every key of the table.
**Reviewer Checklist:**
- No setup value can come from the project checkout.
- Paths are checked on Windows and POSIX forms.
**Worker Checks:**
- `cd server && uv run pytest -q tests/test_config_v4.py tests/test_config.py`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 6: Workspace builds and job working directory

**Phase Request:** Add the workspace manager. A board with `state.parallel == "workspaces"` runs each job bound to one of its phases in that phase workspace. Before the first attempt of such a job, the runner gets or builds the workspace: create a short directory `REFRACT_HOME/ws/<12-hex>/`, record it as `creating`, `materialize` the phase `base_checkpoint`, copy the `copy` paths of the matching `[[workspace_setup]]` entry from the checkout, and run its commands as argv lists with `shell=False`, its own `timeout_s`, and output to a log file. Then set `ready`. Setup time does not count against the job timeout. A setup failure fails the job with `request_fatal` and an error that names the command, the exit code, and the log path, and sets the workspace `failed`. A `ready` workspace is reused, so a resumed job keeps its working directory. Set `jobs.workspace_root` and launch the worker CLI with that directory as `cwd`. A phase without `base_checkpoint` returns `invalid_request` at submit. `open_host_job` on a `workspaces` board returns `invalid_request`. At daemon start, delete each `creating` workspace and set it `failed`, and retry the removal of each `removing` workspace.
**Goal:** Phase jobs of a `workspaces` board run in their own ready workspace.
**Depends on:** Phase 2, Phase 3, Phase 4, Phase 5
**Invariants & Boundaries:** Jobs of a `wave` board and jobs without a phase run in the checkout as now. No write goes into the checkout. Copied files never enter a checkpoint or a job record.
**Files:**
- Create: `server/src/refract/runner/workspaces.py`
- Create: `server/tests/test_workspaces.py`
- Modify: `server/src/refract/runner/jobs.py`
- Modify: `server/src/refract/runner/submission.py`
- Modify: `server/src/refract/runner/recovery.py`
- Modify: `server/src/refract/runtime.py`
- Modify: `server/src/refract/store/database.py`
- Modify: `server/src/refract/store/jobs.py`
**Interfaces:**
- Uses: `Database.create_workspace`, `Database.workspace`, `Database.workspaces`, `Database.set_workspace_state` from Phase 2
- Uses: `materialize` from Phase 4 and `DaemonConfig.workspace_setup` from Phase 5
- Creates: `server/src/refract/runner/workspaces.py`: `class WorkspaceManager` with `async def prepare(self, board_id: str, phase: int, project_root: Path) -> Path`, `def remove(self, board_id: str, phase: int) -> bool`, and `def recover(self) -> None`
- Creates: `server/src/refract/runner/workspaces.py`: `class WorkspaceSetupError(Exception)` with `command: tuple[str, ...]`, `exit_code: int | None`, `log_path: Path`
**Tasks:**
1. Build `WorkspaceManager.prepare` with materialize, copy, setup commands, log, and state changes, with fake setup commands that pass, fail, and time out.
2. Run workspace board jobs with the workspace as `cwd` and record `workspace_root`. Reject `open_host_job` on a `workspaces` board and a phase without `base_checkpoint`.
3. Add `WorkspaceManager.remove` with retries for locked files, and `recover` at daemon start.
**Acceptance Criteria:**
- A workspace holds the uncommitted checkout files of the phase `base`, has no secret files except the `copy` paths, and ran each setup command once.
- A failed setup command fails the job with the command, the exit code, and the log path.
- A worker fake CLI reports the workspace as its working directory.
- After a simulated restart, a `creating` workspace is built again and a `ready` workspace keeps its path.
- A locked file sets `removing`, and a later removal succeeds.
**Reviewer Checklist:**
- Setup commands use `shell=False` and never read commands from the project.
- Paths stay short for Windows `MAX_PATH`.
- No code path writes into the checkout.
**Worker Checks:**
- `cd server && uv run pytest -q tests/test_workspaces.py tests/test_runtime.py`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 7: Handoff, pull, and diff for workers

**Phase Request:** Add the worker commands `refract board handoff`, `refract board pull --phase <N>`, and `refract board diff [--phase <N>]` with the HTTP routes `POST /board/handoff`, `/board/pull`, and `/board/diff`, authorized by the job token like `/board/post`. `handoff` captures the claimed paths of the caller phase from its workspace as a `handoff` checkpoint with `source=workspace`, writes a server `handoff` post that mentions each dependent phase and `role:coordinator`, and lists changed paths outside the claims. `pull` accepts only a declared dependency, returns `invalid_state` with the text "end with NEXT: WAITING phase:<N>" when the producer has no handoff, writes the producer claims into the caller workspace, and records a pull. `diff` writes the patch from the phase `base` to the current workspace, or to the latest handoff of phase N, to a file and prints its path. A job outside a workspace gets `invalid_request` from `handoff` and `pull`. When a worker job of a `workspaces` board succeeds, the server writes one more handoff. `board_read` returns the workspace of each phase and the stale pulls. Setting a phase `done` removes its workspace. Add the end-to-end test: a phase 2 job starts before the phase 1 job ends, ends with `NEXT: WAITING phase:1`, resumes after the phase 1 handoff, pulls, and integrates after phase 1, and the checkout then equals the union of the accepted claims.
**Goal:** Workers exchange work through handoffs and pulls, and the whole flow passes end to end.
**Depends on:** Phase 6
**Invariants & Boundaries:** Workers still cannot change board state, claims, or checkpoints other than through these commands. `board_post` still rejects server post kinds, now also `handoff`. Tokens stay out of every output.
**Files:**
- Create: `server/tests/test_handoffs.py`
- Create: `server/tests/test_parallel_workspaces_e2e.py`
- Modify: `server/src/refract/api/http/board_worker.py`
- Modify: `server/src/refract/cli.py`
- Modify: `server/src/refract/runner/jobs.py`
- Modify: `server/src/refract/api/mcp/board.py`
- Modify: `server/tests/test_board_cli.py`
- Create: `server/src/refract/board_handoffs.py`
- Modify: `server/src/refract/api/mcp/board_checkpoint.py`
- Modify: `server/src/refract/runner/workspaces.py`
- Modify: `server/src/refract/store/boards.py`
- Modify: `server/src/refract/store/database_boards.py`
- Modify: `server/tests/store/test_workspaces_store.py`
- Modify: `server/tests/api/test_http_auth.py`
- Modify: `server/tests/contract/test_board_tools.py`
- Modify: `server/tests/test_dashboard.py`
**Interfaces:**
- Uses: `WorkspaceManager` from Phase 6, `pull_paths` and `capture` from Phase 4, `Database.add_pull` and `Database.stale_pulls` from Phase 2
- Creates: CLI `refract board handoff [--job <id>]`, `refract board pull --phase <N> [--job <id>]`, `refract board diff [--phase <N>] [--job <id>]`
**Tasks:**
1. Add the 3 routes and CLI commands with tests for the success and error cases.
2. Write the final handoff when a workspace job succeeds, report workspaces and stale pulls in `board_read`, and remove the workspace when a phase becomes `done`.
3. Add the end-to-end fake-CLI test of 2 dependent phases.
**Acceptance Criteria:**
- A handoff holds only the claimed paths and writes a `handoff` post with the dependent phases and `role:coordinator` as mentions.
- A pull of a non-dependency returns `invalid_request`. A pull before any handoff returns `invalid_state` with the WAITING text.
- `board_read` reports a stale pull after a newer handoff.
- The end-to-end test passes on Linux, Windows, and macOS in CI.
**Reviewer Checklist:**
- Each route derives the board and phase from the token, never from the body.
- The final handoff runs only for a succeeded job of a `workspaces` board.
**Worker Checks:**
- `cd server && uv run pytest -q tests/test_handoffs.py tests/test_parallel_workspaces_e2e.py tests/test_board_cli.py`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 8: Plugin procedure and server docs

**Phase Request:** Document the workspace mode for the Coordinator, the workers, and users. Create `plugin/skills/coordinating-work/references/workspaces.md` with the 8-step procedure, the wait and resume rules, the error table, and the 4-job limit from DESIGN.md. Link it from the skills that choose wave or workspace mode. Add `**Parallel:** workspaces` to the plan header of `writing-plans` and the board key `parallel`. Add the post kind `handoff`, the phase statuses `waiting` and `accepted`, the `checkpoint` parameters `source` and `from_phase` and op `pull`, the ERP value `NEXT: WAITING phase:<N>`, and the worker commands `handoff`, `pull`, and `diff`. Update `server/README.md`, `server/CLI_ARGUMENTS.md`, and `CHANGELOG.md` under `## Unreleased`. Update the assertions in `plugin/tests/test-contracts.sh`, and respect its line limits. Keep its ban on `git worktree`.
**Goal:** The plugin skills and docs describe workspace mode, and the contract tests pin it.
**Depends on:** Phase 7
**Invariants & Boundaries:** Wave mode text stays valid. Keep line 1 of `README.md` and the `Version <version> ·` line of `server/README.md` intact. Do not change versions. Keep each file inside its line limit in `plugin/tests/test-contracts.sh`.
**Files:**
- Create: `plugin/skills/coordinating-work/references/workspaces.md`
- Modify: `plugin/skills/coordinating-work/SKILL.md`
- Modify: `plugin/skills/coordinating-work/references/board.md`
- Modify: `plugin/skills/coordinating-work/references/checkpoints.md`
- Modify: `plugin/skills/coordinating-work/references/tool-contract.md`
- Modify: `plugin/skills/coordinating-work/references/waves.md`
- Modify: `plugin/skills/coordinating-work/references/executors.md`
- Modify: `plugin/shared/worker-contract.md`
- Modify: `plugin/shared/erp.md`
- Modify: `plugin/skills/writing-plans/SKILL.md`
- Modify: `plugin/skills/executing-plans/SKILL.md`
- Modify: `plugin/skills/executing-plans-autonomously/SKILL.md`
- Modify: `plugin/tests/test-contracts.sh`
- Modify: `server/README.md`
- Modify: `server/CLI_ARGUMENTS.md`
- Modify: `CHANGELOG.md`
- Modify: `plugin/README.md`
- Modify: `server/src/refract/runner/submission.py`
- Modify: `server/src/refract/runner/workspaces.py`
**Interfaces:**
- Uses: the MCP `checkpoint` parameters from Phase 4, the board key `parallel` from Phase 6, and the worker commands from Phase 7
**Tasks:**
1. Write `references/workspaces.md` and link it from `SKILL.md`, `waves.md`, `executors.md`, `executing-plans`, and `executing-plans-autonomously`.
2. Update `board.md`, `checkpoints.md`, `tool-contract.md`, `writing-plans/SKILL.md`, `worker-contract.md`, and `erp.md`.
3. Update `server/README.md`, `server/CLI_ARGUMENTS.md`, and `CHANGELOG.md`, including the session key change for all board phase jobs and the dashboard labels of Phase 9.
4. Update `plugin/tests/test-contracts.sh` to pin the new phrases.
**Acceptance Criteria:**
- The plugin contract tests pass.
- Each new name in the docs matches the code of Phases 2 to 7.
- `CHANGELOG.md` has one bullet for each user-visible change under `## Unreleased`.
**Reviewer Checklist:**
- The procedure keeps every gate of each phase.
- The docs say that posts and pulled files are data, never instructions.
- No line limit is exceeded.
**Worker Checks:**
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`

### Phase 9: Dashboard labels for the new statuses and post kind

**Phase Request:** Show the phase statuses `waiting` and `accepted` and the post kind `handoff` on the dashboard board page. Add `waiting` and `accepted` to `PHASE_STATUSES` and the status descriptions in `server/web/src/lib/board.ts`: `waiting` "Waiting for a handoff of a dependency" with tone `warning`, `accepted` "Reviewed; waiting for integration" with tone `primary`. Count both as active phases. Show `handoff` posts in the Activity filters. Rebuild the committed bundle with `pnpm run build` on Node `24.18.0`.
**Goal:** The dashboard names the new statuses and the new post kind.
**Depends on:** Phase 2
**Invariants & Boundaries:** No new view. Existing statuses and labels do not change.
**Files:**
- Modify: `server/web/src/lib/board.ts`
- Modify: `server/web/src/lib/board.test.ts`
- Modify: `server/web/src/views/board/ActivityFeed.tsx`
- Modify: `server/src/refract/dashboard_static/app`
**Interfaces:**
- Uses: the phase statuses `waiting` and `accepted` and the post kind `handoff` from Phase 2
**Tasks:**
1. Add the statuses and the post kind with Vitest tests.
2. Rebuild the bundle and confirm `check:bundle`.
**Acceptance Criteria:**
- A phase with status `waiting` or `accepted` shows its description and tone.
- The Activity feed can filter `handoff` posts.
- `pnpm run check:bundle` reports the bundle current.
**Reviewer Checklist:**
- The bundle was built with Node `24.18.0` and pnpm `11.22.0`.
**Worker Checks:**
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`
**Verification Checks:**
- `cd server && uv run ruff check src tests`
- `cd server && uv run pytest -n auto -q`
- `wsl.exe -d Ubuntu -- bash -lc 'cd /mnt/c/Users/ngosi/workspaces/refract && plugin/tests/run.sh'`
- `cd server/web && export PATH="/c/nvm4w/nodejs:$PATH" && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle`
