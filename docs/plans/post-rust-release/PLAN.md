# Post Rust Release Follow-ups

**Status:** backlog, not scheduled. No Refract board exists for this slug.
**Source:** the work after plan `rust-server-port`, PR #68 and release `v5.0.8`.
**Written:** 2026-12-25

This file is a backlog, not a phased plan. Before execution, run `refract:writing-plans` to turn the selected items into phases with Files, Worker Checks, and Verification Checks.

Items A and F concern one developer machine. The GitHub repository is public, so remove or move these two items before you commit this file.

## Starting state

- PR #68 is squash-merged as `fe5d976`. `v5.0.8` is tagged on `f88b90f` with binaries for 5 targets.
- Start new work from `origin/main`. The local `main` at `bb16311` has diverged from `origin/main` because of the squash merge.
- The published `install.ps1` installed 5.0.8 into a temporary directory. The `doctor` command of that binary read the real config with an empty `profile_issues`.

## Priority

| Order | Item | Type | Depends on |
|---|---|---|---|
| 1 | F. Rotate `mcp_token` | Security, one machine | none |
| 2 | A. Move this machine to Rust 5.0.8 | Operation, one machine | none, F can use the same restart |
| 3 | E. Dependabot alert 51, `vite` | Security | none |
| 4 | C. PID reuse in `taskkill /T` | Possible defect | none |
| 5 | B. Three flaky tests | CI reliability | none |
| 6 | D. Quality review of the Rust server | Review | C, so that the review reads the final code |
| 7 | G. CI runners and duplicate jobs | CI cost | none |
| 8 | H. Other debt | Debt | none |
| 9 | I. Remove the Python server | Cleanup, separate plan | A, B, D, and one release after 5.0.8 |

## A. Move this machine to Rust 5.0.8

**Evidence**

- The machine runs Python 5.0.7 from `uv tool`. The daemon listens on 127.0.0.1:8765.
- The HKCU Run value `Refract` starts `pythonw.exe -m refract serve`.
- `refract channel` and `refract watch` hold the Python files while a Claude Code session is open.

**Tasks**

1. Make sure that no Refract job is active.
2. Close all Claude Code sessions.
3. In a separate terminal, run:

   ```bash
   uv tool install --force "refract @ git+https://github.com/sitien173/refract#subdirectory=server"
   refract stop
   refract update
   ```

4. In a new terminal, run:

   ```bash
   refract service install
   refract status
   claude plugin marketplace update refract && claude plugin update refract@refract
   ```

**Acceptance**

- `refract --version` prints 5.0.8 or later, and the command resolves to the Rust binary.
- `refract status` reports a running daemon.
- The Run value no longer starts `pythonw.exe`.
- The dashboard shows the earlier jobs and boards.
- The daemon starts again after a sign-out and sign-in.

**Rollback:** run the `uv tool install` command of task 3 again.

**Not verified:** this sequence on the real home directory. The move from Python passed only against a local fake release.

## B. Flaky tests

Each test failed one time in CI.

### B1. `telemetry_does_not_flush_pending_text`

- **Location:** `server-rs/crates/refract/src/runner/invocation.rs:773`
- **Evidence:** Windows, release run 51801947866 attempt 1, job 160147020377. The test got deltas "a" and "b" and expected "ab". Attempt 2 passed.
- **Suspected, not verified:** a real-time text flush timer fires between the two deltas on a loaded runner.
- **Tasks:** confirm the cause with an artificial delay between the deltas. If it is confirmed, control the clock in the test and do not increase a timeout.

### B2. "jump to latest lands at the bottom on a 414 px screen"

- **Location:** `server/web/e2e/mobile.spec.ts:109`, failure at line 155
- **Evidence:** macOS, Rust server, run 51801820592, job 160146542110. The "Jump to latest" button was not visible in 5000 ms. The other 43 tests passed.
- **Cause:** unknown.
- **Tasks:** repeat the test under load, keep the Playwright trace, and decide whether the defect is in the test or in the dashboard.

### B3. `test_golden.py` `[003_submit_ok]`

- **Location:** `server/tests/golden/test_golden.py`
- **Evidence:** Windows, Python server, run 51798487840 attempt 1, job 160136985891. `$.body.job.state` was `running` and the test expected `queued`.
- **Cause from the code:** the Python submit reply can hold the job after dispatch. The Rust server returns the job from before dispatch through `enqueue_record` in `runtime.rs`.
- **Tasks:** make the Python reply use the job from before dispatch, or accept this failure until item I removes the Python server.

**Acceptance for B1 to B3**

- Each cause is reproduced, or is recorded as not reproduced with the attempt count.
- Each corrected test passes 50 consecutive runs under load on the platform where it failed.

## C. PID reuse in `taskkill /T`

**Evidence**

- On Windows, a process keeps the PID of its parent after the parent ends. Windows can then give that PID to a new process.
- The test harness had this defect in `descendants()`. A creation-time check in `server/tests/perf/measure.py` corrected it.
- `kill_process_tree` runs `taskkill /T /F` on Windows. Whether `taskkill /T` checks creation times is not verified.
- A local daemon ended without a shutdown log entry on 2026-12-25 near the start of a Windows harness run. The harness defect is a probable cause, not a proven cause.

**Files**

- `server-rs/crates/refract/src/runner/processes.rs`
- `server-rs/crates/refract-agent-cli/src/platform.rs`
- `server/src/refract/runner/processes.py`

**Tasks**

1. Build a test that gives `taskkill /T` a process whose stored parent PID was reused.
2. If `taskkill /T` ends the unrelated process, replace it with a tree walk that compares creation times, or with a Windows job object.
3. If it does not, record the result and close the item.

**Acceptance**

- A regression test shows that an older process with a matching parent PID survives.
- The existing cancel, timeout, and restart tests pass on Linux, Windows, and macOS.

## D. Independent quality review of the Rust server

**Evidence:** plan `rust-server-port` used Rigor `planned`. No phase had an independent quality review.

**Scope, in order**

1. Process control: start, cancel, timeout, and process groups.
2. Updater and installer: download, checksum, replacement, and rollback.
3. Authentication: tokens, bind address, and dashboard access.
4. Migrations: the move of a Python home directory to the Rust server.

**Acceptance**

- Each area has a review with status `PASS`, `PASS_WITH_DEBT`, or `FAIL`, and the paths that it covered.
- Each correctness or security finding is corrected or has an owner.

## E. Dependabot alert 51

**Evidence:** critical, package `vite` in `server/web/pnpm-lock.yaml`, created 2026-12-17, "Network-exposed development server permits remote code execution".

**Tasks**

1. Read the alert for the affected range and the first patched version.
2. Update `vite` and the lock file.
3. Run `pnpm run build` and commit the new bundle if it changed.

**Acceptance**

- `pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle` passes.
- `pnpm run e2e` passes on both servers.
- GitHub closes the alert after the merge.

**Not verified:** whether the development server of this project listens on a network address. The title names the development server, not the built dashboard.

## F. Rotate `mcp_token`

**Evidence:** a local session printed the value of `mcp_token`. `ask_token` was also printed, but it changes at each daemon start. It is not known whether the rotation is done.

**Tasks**

1. Make sure that no Refract job is active.
2. Delete `~/.refract/mcp_token`.
3. Restart the daemon.
4. Update each MCP client that stores the old value.

**Acceptance**

- The daemon rejects the old value.
- Each MCP client connects with the new value.
- No plan, post, log, or commit contains a token value.

## G. CI runners and duplicate jobs

**Evidence**

- GitHub cancelled macOS arm64 jobs several times because it had no runner. These are not code failures.
- Each pull request runs its jobs twice, one time for `push` and one time for `pull_request`.

**Tasks**

1. Limit the `push` trigger to `main` and tags in the workflows that also use `pull_request`.
2. Select a policy for macOS: a different runner label, a retry, or a job that does not block the merge.

**Acceptance**

- One pull request push starts one run of each workflow.
- A merge to `main` and a tag still start all necessary checks.

## H. Other debt

- The Rust CLI does not support `https` values of `REFRACT_ASK_URL`. Add support, or reject the value with a clear error and document it.
- `install.sh` did not run on a real macOS machine. Run it there and record the result.
- `service install` did not run against a real service manager. Run it with systemd, launchd, and the Windows logon entry.

**Acceptance:** each point has a test or a recorded manual result with the platform and version.

## I. Later

- Write a separate plan to delete the Python server one release after 5.0.8. The dashboard in `server/web/` and the black-box tests also live under `server/`, so that plan must keep or move them.
- Clean the local `main` branch without `git reset --hard`. First check for commits that exist only locally:

  ```bash
  git fetch origin
  git log --oneline origin/main..main
  ```

## Decisions needed before scheduling

1. Is B3 corrected in the Python server, or closed by item I?
2. Which macOS policy applies in item G?
3. Which Rigor and Executor apply to items C and D?
