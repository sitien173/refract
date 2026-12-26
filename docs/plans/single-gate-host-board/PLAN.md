# Single Gate and Host Agents on the Board Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `single-gate-host-board`
**Commit:** `feat!: one gate, two executors, and host agents on the board through hooks`

## Outcome & Scope

Refract has one server, one gate, two Executors, two session modes, and no workspace mode. Teammates and sub-agents reach
the board through hooks. The invariants and non-goals are in `DESIGN.md`. The items of `docs/plans/post-rust-release` are
Plan 2, except item I, which is phases 1 and 2 here.

## Execution Rules

The user set these rules for this plan. They replace the 5.0.8 skill text where the two differ.

- Run the checks of a changed part once after the edit. Run the full suite once, in Final Checks.
- The Coordinator accepts the worker's recorded command, exit code, and counts when the candidate diff shows no later edit. It
  runs a check itself only when evidence is missing or does not agree with the diff.
- Do not measure performance. Record an out-of-scope finding as a `note` and do not fix it.
- The installed 5.0.8 daemon and plugin run this plan. Do not install a build of the working tree over them.
- Tests use a temporary `REFRACT_HOME` and a free port, never `~/.refract` or port 8765.

## Baseline Evidence

- Commit `f88b90f`, CI on Linux, Windows, and macOS: workflows `server-rs`, `tests`, `Validate`, and `Release` (run
  51801947866) all succeeded. The working tree adds only `docs/plans/` files to that commit.
- No suite ran again locally, because these runs cover the same code.

### Phase 1: Rust owns the dashboard bundle, the version source, and CI

**Phase Request:** The Rust build, the release, and the version script need no file under `server/src`. Follow DESIGN section 1.
**Goal:** The Rust build, the release, and the version script need no file under `server/src`.
**Depends on:** none
**Invariants & Boundaries:** The served dashboard, the release asset names, and the `.sha256` files stay the same. `server/src/refract/*.py` still exists after this phase. Out of scope: test deletion.
**Files:**
- Modify, create, or delete: `server/web/vite.config.ts`
- Modify, create, or delete: `server/web/scripts/check-bundle.mjs`
- Modify, create, or delete: `server/src/refract/dashboard_static`
- Modify, create, or delete: `server-rs/crates/refract/dashboard`
- Modify, create, or delete: `server-rs/crates/refract/src/api/http/routes.rs`
- Modify, create, or delete: `server-rs/crates/refract/src/lib.rs`
- Modify, create, or delete: `scripts/bump_version.py`
- Modify, create, or delete: `server/tests/test_bump_version.py`
- Modify, create, or delete: `server/tests/test_release_workflows.py`
- Modify, create, or delete: `.github/workflows`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
**Tasks:**
1. Move `server/src/refract/dashboard_static/app` to `server-rs/crates/refract/dashboard`. Change the embed folder in `routes.rs:31`, `outDir` in `vite.config.ts`, and `committed` in `check-bundle.mjs`.
2. Make `server-rs/crates/refract/Cargo.toml` the `SOURCE` of `bump_version.py`. Keep `server/pyproject.toml` and `server/uv.lock` as targets. Read the version from the new source in `release.yml` and `test-contracts.sh:236`. Remove the test at `lib.rs:34` that reads `server/pyproject.toml`, and point the path filter of `plugin.yml` at the new source.
3. Remove `server.yml`. Move its Web job (typecheck, biome, vitest, bundle check) and its `ruff` check of the remaining tests to `server-rs.yml`. Remove `uv build` and the `server-tests` need from `release.yml`. The release has only binaries and `.sha256` files.
**Acceptance Criteria:**
- `git grep dashboard_static -- server-rs server/web scripts .github plugin` finds nothing. `server/src` goes away in Phase 2, and Phase 10 updates the documents.
- `scripts/bump_version.py` changes every target from the Cargo version. `test_bump_version.py` proves it.
- `release.yml` needs `rust-tests`, `plugin-tests`, and `binaries`, and does not need a Python build.
**Reviewer Checklist:**
- No required check is lost when `server.yml` goes away.
- The release still fails when an asset is missing.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract api::http::routes`
- From `server/`: `uv run pytest tests/test_bump_version.py tests/test_release_workflows.py -q`
- From `server/web/`: `pnpm run build && pnpm run check:bundle`
**Verification Checks:**
- `plugin/tests/test-contracts.sh`

### Phase 2: The Python server is gone and its coverage is kept

**Phase Request:** `server-rs/` is the only server, and no tested behavior loses its test. Follow DESIGN section 1.
**Goal:** `server-rs/` is the only server, and no tested behavior loses its test.
**Depends on:** Phase 1
**Invariants & Boundaries:** Black-box suites keep their behavior: `tests/contract`, `tests/e2e`, `tests/golden`, `tests/api`, and the top-level files that the `server-rs.yml` harness lists. Fixtures that Rust tests read stay in `server/tests/fixtures`.
**Files:**
- Modify, create, or delete: `server/src`
- Modify, create, or delete: `server/tests`
- Modify, create, or delete: `server/pyproject.toml`
- Modify, create, or delete: `server/uv.lock`
- Modify, create, or delete: `server-rs/crates`
- Modify, create, or delete: `.github/workflows`
- Modify, create, or delete: `scripts/bump_version.py`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
**Tasks:**
1. Write a coverage map as a `note`: one line for each Python test file that imports `refract`, with its class: black-box (convert), covered by the named Rust test (delete), or gap (port). Start from the "Port of" and "Translations of the cases of" comments in `server-rs`.
2. Port each gap to a Rust test or a black-box test.
3. Delete `server/src`, the covered tests, and the `python_only` marker. Make `REFRACT_BIN` required, with `server-rs/target/debug/refract` as the default. Make `server/pyproject.toml` a test-only project with the name `refract-tests` and no `refract` package. Remove `server/pyproject.toml` and `server/uv.lock` from the targets of `bump_version.py`, because a test-only project has no release version.
4. Run all of `server/tests` in the harness job of `server-rs.yml`. Phase 1 already changed the port check of `test-contracts.sh`.
**Acceptance Criteria:**
- `git grep -lE "^\s*(from|import) refract\b" -- server` finds nothing.
- The coverage map has no open gap.
- The harness reports no `python_only` skip.
**Reviewer Checklist:**
- Sample 10 deleted test files against the coverage map.
- Security tests stay: auth, CSRF, redaction, loopback checks, and token files.
**Worker Checks:**
- `cargo build --manifest-path server-rs/Cargo.toml -p refract`
- The Rust tests that this phase adds, by name
- From `server/`: `uv run pytest -n auto -q` one time, after the last deletion
**Verification Checks:**
- `plugin/tests/test-contracts.sh`

### Phase 3: The server has no workspace mode and uses schema 13

**Phase Request:** The Rust server has no workspace, handoff, or pull code, and a schema 12 database migrates. Follow DESIGN section 2.
**Goal:** The Rust server has no workspace, handoff, or pull code, and a schema 12 database migrates.
**Depends on:** Phase 2
**Invariants & Boundaries:** Waves, checkpoints from the checkout, restore guards, the `:phase:` guard, and one session key for each phase in a multi-phase wave stay. The daemon does not touch `REFRACT_HOME/ws/`.
**Files:**
- Modify, create, or delete: `server-rs/crates/refract/src`
- Modify: `server-rs/crates/refract-agent-cli/src` (comments only)
- Modify, create, or delete: `server/tests`
- Modify: `server/CLI_ARGUMENTS.md` (removed commands only)
- Modify: `plugin/tests/test-contracts.sh` (pins of the removed commands only)
**Interfaces:**
- Creates: column `jobs.role TEXT NULL`, with `worker` or `review` for a host job and null for every other job
**Tasks:**
1. Write the failing migration test from `server/tests/e2e/schema12.sql` with rows that have `waiting`, `accepted`, `handoff`, a workspace, and a pull.
2. Add `schema_v13.rs`: drop `workspaces`, `pulls`, `jobs.workspace_root`, `checkpoints.source`, and `checkpoints.paths`. Map phase `waiting` to `blocked`, phase `accepted` to `reviewing`, and post kind `handoff` to `message`. Add `jobs.role` with `worker` or `review` for host jobs, filled from `agent`, and null for other jobs. Back up to `refract.db.12.bak`.
3. Remove `board_handoffs.rs`, `runner/workspaces.rs`, `store/workspaces.rs`, the workspace parts of `checkpoints.rs`, the worker routes and CLI commands `board handoff`, `pull`, `diff`, `workspace prune`, the prune route, `op=pull`, `source`, `from_phase`, `workspaces`, and `stale_pulls`.
4. Update the tool-surface, board, checkpoint, and golden tests. Delete the workspace test files.
5. Change each comment in `server-rs/crates` that names a file of the deleted Python server, such as `Port of server/src/refract/...` or `Translations of the cases of ...`, so that it describes the Rust module only.
**Acceptance Criteria:**
- `git grep -niE "stale_pulls|board_handoffs|workspace_root|from_phase|handoff" -- server-rs/crates server/tests` finds only the schema and migration code in `store/`, its fixtures, and `server/tests/fixtures/usage/pi.jsonl`.
- A schema 12 database with workspace rows migrates, and its board opens.
- A job in a checkout still blocks a restore.
- `git grep -n "server/src/refract" -- server-rs/crates` finds nothing.
**Reviewer Checklist:**
- The migration loses no job, post, debt row, or checkpoint.
- No kept code path reads a dropped column.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- store:: checkpoints:: runner::`
- From `server/`: `uv run pytest tests/contract tests/golden tests/test_board_cli.py -n auto -q`
**Verification Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`

### Phase 4: The plugin, dashboard, and docs have no workspace mode

**Phase Request:** No instruction, label, or design file describes workspace mode. Follow DESIGN section 2.
**Goal:** No instruction, label, or design file describes workspace mode.
**Depends on:** Phase 3
**Invariants & Boundaries:** Wave instructions stay. CHANGELOG history stays.
**Files:**
- Modify, create, or delete: `plugin/skills`
- Modify, create, or delete: `plugin/shared`
- Modify, create, or delete: `plugin/README.md`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
- Modify, create, or delete: `server/README.md`
- Modify, create, or delete: `server/CLI_ARGUMENTS.md`
- Modify, create, or delete: `server/web/src`
- Modify, create, or delete: `server-rs/crates/refract/dashboard`
- Modify, create, or delete: `docs/plans/parallel-workspaces`
**Tasks:**
1. Delete `references/workspaces.md` and `docs/plans/parallel-workspaces/`. Remove each link, ERP `WAITING`, the `**Parallel:**` header, and the `parallel` board key.
2. Replace the workspace pins in `test-contracts.sh` with one check that the removed terms do not come back.
3. Remove the `waiting` and `accepted` labels and the `handoff` filter from the dashboard, and build the bundle.
**Acceptance Criteria:**
- `git grep -niE "workspaces\.md|parallel: workspaces|board handoff|WAITING phase" -- plugin server` finds only the new negative check.
- The bundle check passes.
**Reviewer Checklist:**
- No dangling link in `plugin/skills`.
**Worker Checks:**
- `plugin/tests/test-contracts.sh`
- From `server/web/`: `pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run src/lib/board.test.ts && pnpm run build && pnpm run check:bundle`
**Verification Checks:**
- The Worker Checks evidence, compared with the candidate diff

### Phase 5: One gate and the SessionStart hook

**Phase Request:** Every session starts as Coordinator, and work is either direct or full gate. Follow DESIGN section 3.
**Goal:** Every session starts as Coordinator, and work is either direct or full gate.
**Depends on:** Phase 4
**Invariants & Boundaries:** The hook always exits 0 within its timeout, prints no token, and does nothing under `REFRACT_JOB_ID`. The Stop and UserPromptSubmit hooks do not change. `test_live_plugin_skills.py` is edited but not run, because it is `live`.
**Files:**
- Modify, create, or delete: `plugin/hooks/hooks.json`
- Modify, create, or delete: `plugin/hooks/refract-session-start.py`
- Modify, create, or delete: `plugin/tests/test-session-start.sh`
- Modify, create, or delete: `plugin/tests/run.sh`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
- Modify, create, or delete: `plugin/skills`
- Modify, create, or delete: `plugin/README.md`
- Modify, create, or delete: `server/tests/test_session_hooks.py`
- Modify, create, or delete: `server/tests/test_live_plugin_skills.py`
**Tasks:**
1. Restore `refract-session-start.py` and `test-session-start.sh` from `91c4824^`. Remove the `EXTREMELY_IMPORTANT` wrapper and the journal template path. Return at once under `REFRACT_JOB_ID`. Keep daemon start, the update notice, and the `REFRACT_DISABLE` text.
2. Write the context: Coordinator role, the direct-work rule of DESIGN section 3, "load `coordinating-work` for all other work", and the worker contract paths.
3. Make `using-refract` loadable by the model again. Replace its Rigor sections with the direct-work rule.
4. Delete `rigor.md`. Replace the board key `rigor` with `quality_review` (`on` or `off`, missing reads as `on`, old `rigor: planned` reads as `off`). Remove `reviewed` and the board without phases. Update `follow-up.md` and `verifying-before-completion`.
**Acceptance Criteria:**
- `git grep -niw rigor -- plugin` finds only the one line that reads old boards and the negative check.
- The hook test covers startup, resume, clear, compact, disabled, worker session, daemon down, and stale update cache.
**Reviewer Checklist:**
- The direct-work rule has the same words in the hook and the skill.
- No risk signal can reach direct work without a user request.
**Worker Checks:**
- `plugin/tests/test-session-start.sh`
- `plugin/tests/test-contracts.sh`
- From `server/`: `uv run pytest tests/test_session_hooks.py -q`
**Verification Checks:**
- The Worker Checks evidence, compared with the candidate diff

### Phase 6: Two session modes and two Executors

**Phase Request:** Session is `long-lived` or `auto`, and Executor is `hybrid` or `external`. Follow DESIGN section 4.
**Goal:** Session is `long-lived` or `auto`, and Executor is `hybrid` or `external`.
**Depends on:** Phase 5
**Invariants & Boundaries:** `from_job` keeps the stored session key. Phases in a multi-phase wave keep their own key.
**Files:**
- Modify, create, or delete: `server-rs/crates/refract/src/store/sessions.rs`
- Modify, create, or delete: `server-rs/crates/refract/src/runner/session_scope.rs`
- Modify, create, or delete: `server-rs/crates/refract/src/runner/submission.rs`
- Modify, create, or delete: `server-rs/crates/refract/src/api/mcp/tools.rs`
- Modify, create, or delete: `server/tests`
- Modify, create, or delete: `plugin/skills`
- Modify, create, or delete: `plugin/agents`
- Modify, create, or delete: `plugin/README.md`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
**Tasks:**
1. Server: under `auto`, use the plan key, as `long-lived` does. The Coordinator passes `fresh=true` for a new session. A stored `fresh` value reads as `auto`.
2. Plugin: rewrite `executors.md` and `worker-session.md` per DESIGN section 4, with teammate first, sub-agent as fallback, and `refract:reviewer` only when no external reviewer exists.
3. Set the defaults `hybrid` and `long-lived` in `board.md` and `follow-up.md`. `--executor` accepts only the two values. Old `subagent` and `inline` boards read as `hybrid`.
**Acceptance Criteria:**
- A sequential phase under `auto` without `fresh` resumes the plan session, and with `fresh=true` starts a new one.
- `follow-up.md` offers two Executors and two session modes, with the defaults first.
**Reviewer Checklist:**
- No text still routes to `subagent`, `inline`, or `fresh` as a mode.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract session`
- `plugin/tests/test-contracts.sh`
**Verification Checks:**
- The Worker Checks evidence, compared with the candidate diff

### Phase 7: The daemon opens, renews, and closes host jobs for hooks

**Phase Request:** Loopback routes manage host jobs, and a host job lives as long as its agent works. Follow DESIGN section 5.
**Goal:** Loopback routes manage host jobs, and a host job lives as long as its agent works.
**Depends on:** Phase 6
**Invariants & Boundaries:** Host tokens stay in `host-tokens/` and in no response or log. The daemon reads only modification times of transcript files. The routes need the daemon token and refuse clients that are not loopback, also in remote mode.
**Files:**
- Modify, create, or delete: `server-rs/crates/refract/src`
- Modify, create, or delete: `server/tests`
- Modify, create, or delete: `docs/plans/single-gate-host-board/DESIGN.md`
**Interfaces:**
- Uses: column `jobs.role` from Phase 3
- Creates: `POST /host-jobs/open` with JSON `{path: string, plan: string, phase: integer, role: "worker" | "review", agent: string, model: string, prompt: string, session_id: string, transcript_path: string}`, which returns `{job_id: string}`
- Creates: `POST /host-jobs/close` with JSON `{job_id: string, state: "succeeded" | "failed", result: string, model: string}`, which returns `{job_id: string, state: string}`
**Tasks:**
1. The Coordinator runs the probe first and records it in a `decision` post: `updatedInput` on `SendMessage`, `updatedInput` without `permissionDecision`, and the stop events and transcript path of an interactive teammate. When a result differs from DESIGN section 5, correct the design before the job starts.
2. Add `POST /host-jobs/open` with `path`, `plan`, `phase`, `role`, `agent`, `model`, `prompt`, `session_id`, and `transcript_path`. It returns the job ID, sets `impl_job` or appends to `fix_jobs`, and stores `role`.
3. Add `POST /host-jobs/close` with `job_id`, `state`, `result`, and `model`. The resolved model replaces the alias, so `review_of` compares exact models.
4. Before the lease sweep ends a job, renew it when a sub-agent transcript of its session changed after the last renewal. Make `cancel` close a host job as `cancelled`. Match `role:` mentions by `jobs.role`. Remove `open_host_job` and `close_host_job` from MCP.
**Acceptance Criteria:**
- A host job with a changing transcript outlives `host_job_lease_s`, and one without changes becomes `interrupted`.
- A post to `role:worker` reaches a host job whose agent name is `refract-worker-x`.
- The tool-surface test lists 10 tools.
- A request without the token or from a non-loopback client gets 401 or 403.
**Reviewer Checklist:**
- Path input: absolute path only, stat only, no content read, no error that reveals file existence.
- Two opens for one phase, and a close after a cancel, leave one correct final state.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract host`
- From `server/`: `uv run pytest tests/contract/test_host_jobs.py tests/contract/test_tool_surface.py tests/contract/test_security.py tests/golden tests/api -n auto -q`
**Verification Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`

### Phase 8: Hooks put teammates and sub-agents on the board

**Phase Request:** A marked agent launch appears on the board with no MCP call by the Coordinator. Follow DESIGN section 5.
**Goal:** A marked agent launch appears on the board with no MCP call by the Coordinator.
**Depends on:** Phase 7
**Invariants & Boundaries:** An unmarked agent call passes with no output and no daemon call. The hook ignores a call that has an `agent_id`. The hook does nothing under `REFRACT_DISABLE`.
**Files:**
- Modify, create, or delete: `plugin/hooks`
- Modify, create, or delete: `plugin/skills`
- Modify, create, or delete: `plugin/shared`
- Modify, create, or delete: `plugin/agents`
- Modify, create, or delete: `plugin/README.md`
- Modify, create, or delete: `plugin/tests`
- Modify, create, or delete: `server/README.md`
- Modify, create, or delete: `server/web/src`
- Modify, create, or delete: `server-rs/crates/refract/dashboard`
**Interfaces:**
- Uses: `POST /host-jobs/open` and `POST /host-jobs/close` from Phase 7
**Tasks:**
1. Write `refract-host-job.py` for `PreToolUse` (`Agent|SendMessage`) and `SubagentStop`, with tests that replay the recorded payloads of the probe against a real daemon.
2. Open: replace the marker with the job ID, name the job by teammate name or `worker-subagent`, and deny the call when the open fails.
3. Close: take the last job ID from the prompt and message entries of the agent transcript, never from a tool result, and the final reply, also a `SubagentHandback` report. Close only when the reply has an ERP or review block.
4. Update `worker-prompt.md`, `executors.md`, `tool-contract.md`, `worker-session.md`, the agents, and the tool list and "Host jobs" section of `server/README.md`. Change the pins that name 12 tools, `open_host_job`, and `close_host_job`. Keep the CHANGELOG pins, because history stays. Show the agent name on the dashboard and the pane.
**Acceptance Criteria:**
- Two parallel marked launches get two jobs, and each reply lands on its own job.
- A stop without an ERP block leaves the job `running`.
- With the daemon down, a marked launch is denied with "Start `refract serve`", and an unmarked launch starts.
**Reviewer Checklist:**
- Marker text in a file, a post, or a tool result opens no job.
- The hook adds no approval that the user did not give.
**Worker Checks:**
- The new hook test script in `plugin/tests/`
- `plugin/tests/run.sh`
- From `server/web/`: `pnpm exec vitest run src/views/BoardsView.test.tsx && pnpm run build && pnpm run check:bundle`
**Verification Checks:**
- The Coordinator does one interactive run with a teammate and one with a sub-agent

### Phase 9: Skills and sub-agents fit Opus 5.6 and the new test rules

**Phase Request:** The plugin text is current, has one owner for each rule, and sets the 4 working rules of DESIGN section 6. Follow DESIGN section 6.
**Goal:** The plugin text is current, has one owner for each rule, and sets the 4 working rules of DESIGN section 6.
**Depends on:** Phase 8
**Invariants & Boundaries:** Keep safety rules, tool contracts, claim rules, untrusted-data rules, and approval rules. Reporting style in the skills does not change.
**Files:**
- Modify, create, or delete: `plugin/skills`
- Modify, create, or delete: `plugin/agents`
- Modify, create, or delete: `plugin/shared`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
- Modify, create, or delete: `plugin/README.md`
**Tasks:**
1. Run the `prompt-audit` procedure on `plugin/skills`, `plugin/agents`, and `plugin/shared` for Opus 5.6. Post the report as a `note`: file and line, pattern, reason, and action.
2. Apply the high-confidence and medium-confidence findings. Merge duplicated rules into the file that owns them.
3. Set the 4 working rules in `worker-contract.md`, `verifying-before-completion`, `review.md`, `waves.md`, and the reviewer rules. Add the plan field `Final Checks`, remove the full suite from phase checks, and define when worker evidence is enough.
4. Change the pins in `test-contracts.sh` only where the pinned text changed.
**Acceptance Criteria:**
- No rule tells an agent to run a passed check again without a later edit.
- The full suite appears only in `Final Checks` and consolidation.
- The audit report lists each removed rule and its reason.
**Reviewer Checklist:**
- Compare each removed line with the audit report. Find a lost safety, approval, or data rule.
**Worker Checks:**
- `plugin/tests/run.sh`
**Verification Checks:**
- The Worker Checks evidence, compared with the candidate diff

### Phase 10: Project documents describe 6.0.0

**Phase Request:** A reader finds only the current behavior, and a user of 5.x knows how to update. Follow DESIGN section Migration.
**Goal:** A reader finds only the current behavior, and a user of 5.x knows how to update.
**Depends on:** Phase 9
**Invariants & Boundaries:** Line 1 of `README.md` and the `Version` line of `server/README.md` stay intact. No version changes here: the Bump version workflow sets 6.0.0 with level `major`.
**Files:**
- Modify, create, or delete: `README.md`
- Modify, create, or delete: `AGENTS.md`
- Modify, create, or delete: `CONTRIBUTING.md`
- Modify, create, or delete: `CHANGELOG.md`
- Modify, create, or delete: `server/README.md`
- Modify, create, or delete: `server/CLI_ARGUMENTS.md`
- Modify, create, or delete: `docs/diagrams`
- Modify, create, or delete: `server/tests/test_mcp_auth.py`
- Modify, create, or delete: `server/web/playwright.config.ts`
- Modify, create, or delete: `server/tests/api/test_http_events.py`
- Modify, create, or delete: `server/tests/api/test_http_from_job.py`
- Modify, create, or delete: `server/tests/api/test_mcp_tasks.py`
- Modify, create, or delete: `server/tests/api/test_responses.py`
- Modify, create, or delete: `server/tests/test_dashboard_api.py`
- Modify, create, or delete: `server/tests/golden/test_golden.py`
- Modify, create, or delete: `plugin/README.md`
- Modify, create, or delete: `plugin/tests/test-contracts.sh`
**Tasks:**
1. Update the layout, the commands, and the conventions in `AGENTS.md`, `README.md`, and `CONTRIBUTING.md` for one server.
2. Write the `## Unreleased` bullets: removed features, new defaults, schema 13, `REFRACT_HOME/ws/`, and what to do with an active board.
3. Pin the `v5.0.8` tag in the "Move from the Python server" section. Update the two diagrams.
**Acceptance Criteria:**
- Each removed tool, command, key, and mode has a CHANGELOG bullet with its replacement.
- Each command in `AGENTS.md` exists.
**Reviewer Checklist:**
- No document names a file that does not exist.
**Worker Checks:**
- `plugin/tests/test-contracts.sh`
**Verification Checks:**
- The Worker Checks evidence, compared with the candidate diff

## Final Checks

Run each command once after Phase 10, on the final files:

- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- From `server/`: `uv run pytest -n auto -q`
- `plugin/tests/run.sh`
- From `server/web/`: `pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle && pnpm run e2e`

Linux and macOS run in CI after the push. This machine proves Windows only.
