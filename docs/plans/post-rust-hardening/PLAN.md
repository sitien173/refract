# Post Rust Hardening Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `post-rust-hardening`
**Commit:** `fix(server): repair the baseline, patch vite, and harden the Windows process tree`

## Outcome & Scope

Close backlog items B, C, D, and E of
[`docs/plans/post-rust-release/PLAN.md`](../post-rust-release/PLAN.md), and
repair the two red baseline commands that this plan found.

**Preserved invariants**

- Change the version only through `scripts/bump_version.py`. This plan changes
  no version.
- Add each user-visible change to `## Unreleased` in `CHANGELOG.md`.
- Rebuild and commit `server-rs/crates/refract/dashboard` after any edit under
  `server/web/src` or any change to the Vite build.
- Keep every change portable across Linux, Windows, and macOS.
- Launch workers as argv lists, never through a shell string.
- Keep the exact phrases that `plugin/tests/test-contracts.sh` asserts.
- Keep credentials out of `args` and out of every prompt.

**Out of scope**

- Backlog items A, F, G, H, and I.
- Any Git commit, branch, or history change, except the one optional end commit.
- Any change to the released version number.
- Any change to `docs/plans/post-rust-release/PLAN.md`.

**Already closed, no phase**

Backlog item B3 is closed. Commit `f516383` deleted `server/src`.
`tests/golden/test_golden.py -k 003_submit_ok` passes against the Rust binary:
1 passed, 139 deselected, measured on 2026-12-27.

## Baseline Evidence

Measured on `main` at `027d46d`, on Windows 11, Node v26.15.1, on 2026-12-27.

- `cargo fmt --manifest-path server-rs/Cargo.toml --check`: pass
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`: pass
- `cargo test --manifest-path server-rs/Cargo.toml`: pass
- `plugin/tests/run.sh`: pass, 78 pass, 0 fail
- `uv run ruff check tests`: pass
- `pnpm run typecheck`: pass
- `pnpm exec biome ci .`: pass, 120 files, 1 info
- `pnpm run check:bundle`: pass, bundle current, 3 files
- `uv run pytest -n auto -q`: **fail**, 1 failed, 702 passed, 1 skipped, 479.07s
- `pnpm exec vitest run`: **fail**, 6 failed, 626 passed, 42 files

Phase 1 repairs the 2 failing commands. Every later phase runs on a green base.

---

### Phase 1: Green baseline

**Phase Request:** The plan base has 2 red commands, and no later phase can
prove anything until they pass. First, `pnpm exec vitest run` fails with 6
tests in 2 files. Node v26.15.1 defines a global `localStorage` that is
`undefined` unless the process gets `--localstorage-file`. That global shadows
the jsdom `localStorage` and `sessionStorage` that the tests expect. The error
is `TypeError: Cannot read properties of undefined (reading 'length')` at
`server/web/src/views/LoginView.test.tsx:69`. The other 5 failures sit in
`server/web/src/components/UpdateBanner.test.tsx`. Bind the jsdom window
storages to the globals in the existing setup file
`server/web/src/test/setup.ts`, which `server/web/vite.config.ts:27` already
loads. Do not rewrite the tests to use `window.localStorage`, because that
touches many files and does not stop the next occurrence. Second,
`uv run pytest -n auto -q` fails with
`tests/test_dashboard_api.py::test_get_jobs_repo_metadata_options_filter_and_pagination`,
an assertion at `server/tests/test_dashboard_api.py:431` about the order of
`body["options"]["repos"]`. The same test passes alone in 8.76s, so it is
order-dependent or state-dependent under `-n auto` on worker `popen-gw1`. Find
the shared state and isolate it. Do not mark the test skipped, and do not
remove the assertion.

**Goal:** Both `pnpm exec vitest run` and `uv run pytest -n auto -q` pass.
**Depends on:** none
**Invariants & Boundaries:** Change no production behaviour. Do not weaken an
assertion. Do not add a longer timeout as a fix. Do not edit any file under
`server-rs/crates/refract/dashboard` by hand.
**Files:**
- Modify: `server/web/src/test/setup.ts`
- Modify: `server/tests/test_dashboard_api.py`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Reproduce the 6 vitest failures. Record the Node version and the warning
   text.
2. Bind `globalThis.localStorage` and `globalThis.sessionStorage` to the jsdom
   window storages in `server/web/src/test/setup.ts`, and clear them between
   tests.
3. Reproduce the pytest failure under `-n auto`. Name the shared state in a
   note before the fix.
4. Isolate that state so the test passes under `-n auto` and alone.

**Acceptance Criteria:**
- `pnpm exec vitest run` exits 0 with 0 failed tests.
- `uv run pytest -n auto -q` exits 0 with 0 failed tests, in 3 consecutive runs.
- `server/web/src/views/LoginView.test.tsx` and
  `server/web/src/components/UpdateBanner.test.tsx` are unchanged.
- The assertion at `server/tests/test_dashboard_api.py:431` still compares the
  full expected `repos` list.

**Reviewer Checklist:**
- Does the setup file restore the jsdom storages rather than install a stub that
  hides a real defect?
- Does any test still share mutable state across `-n auto` workers?
- Does the pytest fix change production code, which would be out of scope?

**Worker Checks:**
- `cd server/web && pnpm exec vitest run`
- `cd server && uv run pytest -n auto -q`
- `cd server && uv run ruff check tests`
- `cd server/web && pnpm run typecheck`
- `cd server/web && pnpm exec biome ci .`

---

### Phase 2: Patch the vite advisory

**Phase Request:** Dependabot alert 51 is open. It is critical, advisory
GHSA-p4f5-76q4-ffq7, CVE-2026-140097, "Vite: Network-exposed development server
permits remote code execution". The vulnerable range is `>= 7.0.0, < 7.3.8`.
The first patched version is 7.3.8. `server/web/pnpm-lock.yaml:90-92` resolves
`vite` to 7.3.7. `server/web/package.json:46` declares `^7.2.2`, which already
admits 7.3.8, so a lockfile update should be enough. Raise the declared range
only if the lockfile cannot reach a patched version. Vite builds the committed
dashboard bundle at `server-rs/crates/refract/dashboard`, so run
`pnpm run build` and commit the new bundle. Record one more fact in the
changelog entry or a note: `server/web/vite.config.ts` sets no `server` key,
so this project's exposure to the advisory is not established. Patch anyway,
because the alert is critical and the update is cheap.

**Goal:** `vite` resolves to 7.3.8 or later, and the committed bundle matches.
**Depends on:** Phase 1 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** Keep the `AGENTS.md` dashboard bundle invariant.
Change no application source under `server/web/src`. Do not upgrade any other
package unless pnpm requires it for the resolution, and name each one if so.
**Files:**
- Modify: `server/web/pnpm-lock.yaml`
- Modify: `server/web/package.json`
- Modify: `server-rs/crates/refract/dashboard`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Update `vite` to 7.3.8 or later and write the new lockfile.
2. List every other package whose version the resolution changed.
3. Run `pnpm run build` and commit the new bundle.
4. Add the changelog entry, naming the CVE and the advisory.

**Acceptance Criteria:**
- `server/web/pnpm-lock.yaml` resolves `vite` to 7.3.8 or a later version.
- `pnpm run check:bundle` exits 0.
- `pnpm exec vitest run` exits 0.
- `pnpm run e2e` exits 0.
- `CHANGELOG.md` has a bullet under `## Unreleased` that names CVE-2026-140097.

**Reviewer Checklist:**
- Does the lockfile hold any remaining `vite` entry below 7.3.8?
- Did any unrelated package change version without a reason in the notes?
- Does the committed bundle match a fresh `pnpm run build`?

**Worker Checks:**
- `cd server/web && pnpm install`
- `cd server/web && pnpm run typecheck`
- `cd server/web && pnpm exec biome ci .`
- `cd server/web && pnpm exec vitest run`
- `cd server/web && pnpm run build`
- `cd server/web && pnpm run check:bundle`
- `cd server/web && pnpm run e2e`

---

### Phase 3: Decide and fix PID reuse in the Windows tree kill

**Phase Request:** On Windows a child keeps its parent's PID after the parent
ends, and Windows can give that PID to an unrelated new process. Two code paths
differ today. `server-rs/crates/refract-agent-cli/src/platform.rs:199-207`
prefers `TerminateJobObject` for a PID that
`platform.rs:320-352` tracked with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and
falls back to `taskkill`. `server-rs/crates/refract/src/runner/processes.rs:314-316`
has no job lookup and no creation-time check: it runs `taskkill /PID <id> /T /F`
on a stored PID. Its Windows callers are the timeout cleanup at
`processes.rs:112`, the cancel watcher at
`server-rs/crates/refract/src/runner/drivers.rs:713-716` and `:731`, and
`WorkerProcess::kill` at `processes.rs:476-490`. Whether `taskkill /T` itself
checks creation times is not verified, so get the evidence first. Build a
Windows test that gives `taskkill /T` a stored parent PID that Windows reused.
If `taskkill /T` ends the unrelated process, replace that path with a job object
or a creation-time tree walk, and keep a regression test. If it does not, record
the measured result in a note and change no production code. Both dependencies
already exist: `windows-sys` 0.61 with `Win32_System_JobObjects` at
`server-rs/crates/refract-agent-cli/Cargo.toml:22`, and `process-wrap` 11.1.0
with the `job-object` feature at `server-rs/crates/refract/Cargo.toml:22`.
`server/tests/perf/measure.py:154-164` and `:222-237` hold the reference
creation-time check. Note that the backlog named
`server/src/refract/runner/processes.py`, which commit `f516383` deleted. That
file is not in scope, because it does not exist.

**Goal:** The PID-reuse behaviour of the Windows tree kill is measured, and the
code is fixed if the measurement shows a defect.
**Depends on:** Phase 2 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** Keep the existing cancel, timeout, and restart
behaviour on Linux and macOS unchanged. Gate every Windows-only test with
`cfg(windows)`. Do not change the `refract-agent-cli` job-object path unless the
measurement shows a defect there too.
**Files:**
- Modify: `server-rs/crates/refract/src/runner/processes.rs`
- Modify: `server-rs/crates/refract-agent-cli/src/platform.rs`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Write a `cfg(windows)` test that makes a process whose stored parent PID
   Windows reused, then calls the tree kill on that stored PID.
2. Record the measured behaviour of `taskkill /T` in a note, with the Windows
   build number.
3. If the unrelated process dies, replace the `taskkill` path in
   `processes.rs:314-316` with a job object or a creation-time tree walk, and
   keep the test as a regression test.
4. If the unrelated process survives, keep the test as a guard and change no
   production code.

**Acceptance Criteria:**
- A `cfg(windows)` test exists that covers a reused parent PID, and it passes.
- The note names the measured behaviour and the Windows build number.
- `cargo test --manifest-path server-rs/Cargo.toml` exits 0.
- `uv run pytest -n auto -q` exits 0, which covers cancel, timeout, and restart.
- No change appears in a non-Windows code path without a reason in the notes.

**Reviewer Checklist:**
- Does the new test really create a PID-reuse condition, or does it only
  simulate one?
- If the code changed, does the new path still end a grandchild whose parent
  already exited, which the `platform.rs:185-186` comment claims `taskkill /T`
  misses?
- Is every new `unsafe` block justified and bounded?
- Does the cancel watcher at `drivers.rs:713-716` still handle a PID whose
  process already exited?

**Worker Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `cd server && uv run pytest -n auto -q`

---

### Phase 4: Fix the telemetry text-flush flake

**Phase Request:** The test `telemetry_does_not_flush_pending_text` at
`server-rs/crates/refract/src/runner/invocation.rs:778` failed one time in CI on
Windows, in release run 51801947866 attempt 1, job 160147020377. The test got
the deltas "a" and "b" and expected the single row "ab". Attempt 2 passed. The
suspected cause is the real-time text-flush timer. `invocation.rs:25` sets
`TEXT_FLUSH = Duration::from_millis(150)`. `invocation.rs:228-233` builds the
deadline with `tokio::time::sleep(self.text_flush)`, and `invocation.rs:287-290`
spawns it when no timer is pending. `invocation.rs:294-298` shows that a
telemetry event does not flush text, but `consume` holds the state lock while
`record_stream_event` awaits `database.append_stream` at `invocation.rs:155`,
`:238`, and `:305-307`. On a loaded runner that await can exceed 150 ms, so the
timer flushes "a" before "b" arrives. Confirm this cause first with an
artificial delay between the two deltas. Only then fix it. `with_clock` at
`invocation.rs:361-366` injects a clock for the threshold checks at
`invocation.rs:264` and `:287`, but it does not control the `sleep`. Control the
clock in the test, or set a long `text_flush` as the helper at
`invocation.rs:898` already does. The backlog forbids a longer timeout as the
fix.

**Goal:** The test fails for the confirmed cause before the fix, and passes
deterministically after it.
**Depends on:** Phase 3 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** Keep the production flush behaviour and the 150 ms
value unchanged. Do not increase a timeout to hide the race. Do not change any
other test in the file.
**Files:**
- Modify: `server-rs/crates/refract/src/runner/invocation.rs`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Add a temporary delay between the two deltas and record whether the test
   fails. Put the result in the notes.
2. If the cause is confirmed, make the test control the flush, with a clock or a
   long `text_flush`.
3. If the cause is not confirmed, record the attempt count and the method, and
   leave the test unchanged.
4. Remove the temporary delay.

**Acceptance Criteria:**
- The notes state whether the cause reproduced, and how many attempts ran.
- `telemetry_does_not_flush_pending_text` passes 50 consecutive runs on Windows.
- `TEXT_FLUSH` at `invocation.rs:25` is still 150 ms.
- No production code path changed, or the notes justify each change.

**Reviewer Checklist:**
- Does the fix remove the real-time dependency, or only make the window wider?
- Does the test still prove that a telemetry event does not flush pending text?
- Does the 50-run evidence come from Windows?

**Worker Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`

---

### Phase 5: Fix the mobile "jump to latest" flake

**Phase Request:** The test "jump to latest lands at the bottom on a 414 px
screen" at `server/web/e2e/mobile.spec.ts:109` failed one time in CI on macOS
against the Rust server, in run 51801820592, job 160146542110. The "Jump to
latest" button was not visible within 5000 ms, at the assertion on
`mobile.spec.ts:155`. The other 43 tests passed. The viewport is 414x896, set at
`mobile.spec.ts:4-5`. The pill locator is at `mobile.spec.ts:133`. The body
scrolls the scroller to the top at `:150-152`, sets `visible = events.length` at
`:153`, waits for 551 rows at `:154`, then asserts the pill at `:155`. The
dashboard renders the pill only when `behind` is true, at
`server/web/src/components/TranscriptView.tsx:341-347`. A layout effect sets
`behind` true when the rows change and `following.current` is false, at
`TranscriptView.tsx:303-306`, and calls `followTail` at `:308` when `following`
is true. A document scroll listener clears `following` when the overshoot
exceeds 24 px, at `TranscriptView.tsx:252-258`. The probable race is that the
rows arrive before the scroll listener records the scroll to the top, so the
effect re-follows the tail and the pill never appears. The route mock at
`mobile.spec.ts:121-129` is a second candidate. Repeat the test under load, keep
the Playwright trace, then decide whether the defect is in the test or in the
dashboard. State the decision and the evidence in the notes.

**Goal:** The cause is identified with a trace, and the test passes
deterministically under load.
**Depends on:** Phase 4 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** If the defect is in the dashboard, keep the
`AGENTS.md` bundle invariant and rebuild. Do not raise the 5000 ms timeout as
the fix. Do not change any other test in the file.
**Files:**
- Modify: `server/web/e2e/mobile.spec.ts`
- Modify: `server/web/src/components/TranscriptView.tsx`
- Modify: `server-rs/crates/refract/dashboard`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Run the test under load until it fails, and keep the Playwright trace. Record
   the attempt count.
2. From the trace, decide whether the defect is in the test or in the dashboard,
   and write the evidence in the notes.
3. Apply the fix in the component that the evidence names.
4. If `server/web/src` changed, run `pnpm run build` and commit the bundle.

**Acceptance Criteria:**
- The notes name the cause with trace evidence, or record that it did not
  reproduce, with the attempt count.
- The test passes 50 consecutive runs under load.
- `pnpm run check:bundle` exits 0.
- The assertion at `mobile.spec.ts:155` still uses a 5000 ms default timeout.

**Reviewer Checklist:**
- Does the fix address the identified race, or does it only retry?
- If `TranscriptView.tsx` changed, does the pill still stay hidden when the user
  is at the bottom?
- Is the committed bundle current?

**Worker Checks:**
- `cd server/web && pnpm run typecheck`
- `cd server/web && pnpm exec biome ci .`
- `cd server/web && pnpm exec vitest run`
- `cd server/web && pnpm run build`
- `cd server/web && pnpm run check:bundle`
- `cd server/web && pnpm run e2e`

---

### Phase 6: Review process control

**Phase Request:** The plan `rust-server-port` ran with Rigor `planned`, and no
phase had an independent quality review. Audit area 1 of the Rust server:
process start, cancel, timeout, and process groups. Read these entry points.
`server-rs/crates/refract/src/runner/processes.rs`, 905 lines: the deadline loops
at `:103-122` and `:164-168`, `taskkill` at `:141-178`, `kill_process_tree` at
`:314-316`, `kill_stale_group` at `:395-418`, `KillOnClose` at `:196-277`,
`WorkerProcess::kill` at `:476-490`, and `spawn_worker` at `:535-539`.
`server-rs/crates/refract-agent-cli/src/platform.rs`, 473 lines: the whole kill
and job-object section at `:185-352`.
`server-rs/crates/refract-agent-cli/src/transport.rs`, 1358 lines: the spawn and
tracking at `:512-513`, and the timeout tests at `:1128-1300`.
`server-rs/crates/refract/src/scheduling/cancellation.rs`, 337 lines, in full.
`server-rs/crates/refract/src/runner/drivers.rs`, 3567 lines: the cancel watcher
at `:704-731` only. Look for a leaked process, a lost cancel, a kill of a wrong
PID, a deadlock on the state lock, and a platform path that differs without a
reason. Fix every correctness finding and every security finding in this phase.
Record every other finding as debt with the owner
`unassigned, next maintenance plan`. Do not reopen the question that Phase 3
measured; take its result as given.

**Goal:** Area 1 has a review with a status and a path list, and every
correctness and security finding is fixed.
**Depends on:** Phase 5 (shares `CHANGELOG.md`; needs the Phase 3 measurement)
**Invariants & Boundaries:** Change no public interface without a note. Keep
every change portable. Do not widen the scope to the scheduler or the HTTP API.
Do not edit `attempts.rs` or `runtime.rs` in this phase.
**Files:**
- Modify: `server-rs/crates/refract/src/runner/processes.rs`
- Modify: `server-rs/crates/refract/src/runner/drivers.rs`
- Modify: `server-rs/crates/refract-agent-cli/src/platform.rs`
- Modify: `server-rs/crates/refract-agent-cli/src/transport.rs`
- Modify: `server-rs/crates/refract/src/scheduling/cancellation.rs`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Read the named entry points and list every finding with a severity, a path,
   and a line.
2. Fix every correctness and security finding, with a test for each.
3. Write every other finding as a debt row with the owner
   `unassigned, next maintenance plan`.
4. State the covered paths and the status in the notes.

**Acceptance Criteria:**
- The notes carry a review block with a status of `PASS`, `PASS_WITH_DEBT`, or
  `FAIL`, and the exact paths covered.
- Every correctness and security finding is fixed, or has a note that explains
  why a fix is out of scope.
- Each fix has a test that fails before it and passes after it.
- `cargo test --manifest-path server-rs/Cargo.toml` exits 0.

**Reviewer Checklist:**
- Does every finding carry a path and a line?
- Does each fix have a test that proves it?
- Did the audit miss a Windows or a Unix path?

**Worker Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `cd server && uv run pytest -n auto -q`

---

### Phase 7: Review the updater and the installer

**Phase Request:** Audit area 2 of the Rust server: download, checksum,
replacement, and rollback. Read these entry points.
`server-rs/crates/refract/src/updater.rs`, 1459 lines: the checksum functions at
`:347` and `:358`, the digest comparison in `apply` at `:503-509`, and
`replace_binary` at `:420-431`, which copies the current binary to
`previous-binary` at `:422` and restores it on failure at `:426`.
`server-rs/crates/refract/src/installer.rs`, 1066 lines: the plugin install
through the Claude Code CLI, and the file lock that it shares with the updater,
described at `:1-3`. `server-rs/crates/refract/src/scheduling/updates.rs`, 503
lines, in full. Look for an unverified download, a checksum that the code
computes but does not compare, a replacement that can leave no working binary, a
rollback that cannot run, a race between two updaters under the shared lock, and
a path that a non-privileged user can write. Fix every correctness finding and
every security finding in this phase. Record every other finding as debt with
the owner `unassigned, next maintenance plan`.

**Goal:** Area 2 has a review with a status and a path list, and every
correctness and security finding is fixed.
**Depends on:** Phase 6 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** Do not change the release artifact names or the
download URLs. Do not change `scripts/` or the version. Keep every change
portable.
**Files:**
- Modify: `server-rs/crates/refract/src/updater.rs`
- Modify: `server-rs/crates/refract/src/installer.rs`
- Modify: `server-rs/crates/refract/src/scheduling/updates.rs`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Read the named entry points and list every finding with a severity, a path,
   and a line.
2. Trace the failure path of `replace_binary` and state whether a rollback can
   always restore a working binary.
3. Fix every correctness and security finding, with a test for each.
4. Write every other finding as a debt row with the owner
   `unassigned, next maintenance plan`.

**Acceptance Criteria:**
- The notes carry a review block with a status and the exact paths covered.
- The notes state, with line references, whether the checksum gates the
  replacement.
- Every correctness and security finding is fixed, or has a note that explains
  why a fix is out of scope.
- `cargo test --manifest-path server-rs/Cargo.toml` exits 0.

**Reviewer Checklist:**
- Can the updater install a binary whose digest it did not verify?
- Can a failed replacement leave the install with no working binary?
- Does the shared file lock cover both the updater and the installer?

**Worker Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `cd server && uv run pytest -n auto -q`

---

### Phase 8: Review authentication

**Phase Request:** Audit area 3 of the Rust server: tokens, the bind address,
and dashboard access. Read these entry points.
`server-rs/crates/refract/src/api/http/auth.rs`, 334 lines, in full:
`token_matches` at `:33`, `login` at `:61`, `logout` at `:92`, and `session` at
`:108`. `server-rs/crates/refract/src/host_tokens.rs`, 210 lines, in full.
`server-rs/crates/refract/src/daemon_control.rs`, 454 lines: the loopback default
`127.0.0.1` at `:202`, and `post_shutdown`.
`server-rs/crates/refract/src/service.rs`, 1496 lines: the MCP auth load with
`remote_access` at `:170-172`, and the bind at `:179`.
`server-rs/crates/refract/src/config/models.rs`, 1392 lines: `remote_access` at
`:231` and `:265` only. `server-rs/crates/refract/src/api/http/routes.rs`, 1539
lines: the Host-header rebind test at `:1014` only. Look for a token comparison
that is not constant time, a token in a log or an error body, a bind to a
non-loopback address without an explicit opt-in, a route that skips the auth
layer, a session cookie without the right flags, and a host token that outlives
its job. `server-rs/crates/refract/src/runtime.rs:500-502` purges host tokens at
start; confirm that. Exclude `server-rs/crates/refract/src/runner/tokens.rs`,
which holds token usage counters, not authentication. Fix every correctness and
security finding in this phase. Record every other finding as debt with the
owner `unassigned, next maintenance plan`. Keep every real token value out of
the notes and out of every post.

**Goal:** Area 3 has a review with a status and a path list, and every
correctness and security finding is fixed.
**Depends on:** Phase 7 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** Keep the loopback default. Do not change the
`remote_access` configuration key name. Never write a real token value into a
file, a note, or a post. Keep the pinned phrases of `server/README.md` intact.
**Files:**
- Modify: `server-rs/crates/refract/src/api/http/auth.rs`
- Modify: `server-rs/crates/refract/src/api/http/routes.rs`
- Modify: `server-rs/crates/refract/src/host_tokens.rs`
- Modify: `server-rs/crates/refract/src/daemon_control.rs`
- Modify: `server-rs/crates/refract/src/service.rs`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Read the named entry points and list every finding with a severity, a path,
   and a line.
2. State whether `token_matches` at `auth.rs:33` runs in constant time.
3. List every route that reaches a handler without the auth layer.
4. Fix every correctness and security finding, with a test for each, and write
   every other finding as a debt row.

**Acceptance Criteria:**
- The notes carry a review block with a status and the exact paths covered.
- The notes list every unauthenticated route, or state that none exists.
- No token value appears in any changed file, note, or post.
- `cargo test --manifest-path server-rs/Cargo.toml` exits 0.
- `uv run pytest -n auto -q` exits 0.

**Reviewer Checklist:**
- Is the token comparison constant time?
- Can the daemon bind outside loopback without an explicit configuration?
- Does any error body or log line carry a token?
- Does `plugin/tests/run.sh` still pass, which guards the pinned doc phrases?

**Worker Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `cd server && uv run pytest -n auto -q`
- `plugin/tests/run.sh`

---

### Phase 9: Review the store migrations

**Phase Request:** Audit area 4 of the Rust server. The backlog named this area
"the move of a Python home directory to the Rust server", but no function moves
a Python home. The real scope is the store schema migrations and the loader that
reads a home directory that the Python server wrote. Read these entry points.
`server-rs/crates/refract/src/store/schema.rs`, 2778 lines: the header at `:1`
describes the v1 to v11 migrations and the `.bak` retire step.
`server-rs/crates/refract/src/store/schema_v9.rs` 961 lines,
`schema_v11.rs` 774 lines, `schema_v12.rs` 605 lines, `schema_v13.rs` 171 lines,
and `schema_support.rs` 415 lines.
`server-rs/crates/refract/src/store/database.rs`, 2553 lines: the open path and
the Python `Database` facade described at `:1-6`.
`server-rs/crates/refract/src/config/load.rs`, 8014 lines: only the home and
`REFRACT_HOME` handling around `:403`. Look for a migration that is not
idempotent, a migration that can lose data on a partial failure, a version
check that lets an older binary open a newer database, a `.bak` step that can
overwrite a good backup, and a config load that misreads a Python-written file.
Fix every correctness finding and every security finding in this phase. Record
every other finding as debt with the owner `unassigned, next maintenance plan`.

**Goal:** Area 4 has a review with a status and a path list, and every
correctness and security finding is fixed.
**Depends on:** Phase 8 (shares `CHANGELOG.md`)
**Invariants & Boundaries:** Do not add a schema version. Do not change an
existing migration's result for a database that already migrated. Keep
`server/config.v4.toml` loading every supported key.
**Files:**
- Modify: `server-rs/crates/refract/src/store/schema.rs`
- Modify: `server-rs/crates/refract/src/store/schema_support.rs`
- Modify: `server-rs/crates/refract/src/store/database.rs`
- Modify: `server-rs/crates/refract/src/config/load.rs`
- Modify: `CHANGELOG.md`

**Tasks:**
1. Read the named entry points and list every finding with a severity, a path,
   and a line.
2. State whether each migration is idempotent, with a line reference.
3. State what happens when a migration fails in the middle, and whether the
   `.bak` file can be overwritten.
4. Fix every correctness and security finding, with a test for each, and write
   every other finding as a debt row.

**Acceptance Criteria:**
- The notes carry a review block with a status and the exact paths covered.
- The notes state the idempotence of each migration, with line references.
- No schema version was added.
- `cargo test --manifest-path server-rs/Cargo.toml` exits 0.
- `uv run pytest -n auto -q` exits 0.

**Reviewer Checklist:**
- Can a half-finished migration lose a job record?
- Can an older binary open a newer database?
- Does the `.bak` step overwrite a backup that a user still needs?
- Does `server/config.v4.toml` still load?

**Worker Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `cd server && uv run pytest -n auto -q`

---

**Final Checks:**
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `plugin/tests/run.sh`
- `cd server && cargo build --manifest-path ../server-rs/Cargo.toml`
- `cd server && uv run pytest -n auto -q`
- `cd server && uv run ruff check tests`
- `cd server/web && pnpm run typecheck`
- `cd server/web && pnpm exec biome ci .`
- `cd server/web && pnpm exec vitest run`
- `cd server/web && pnpm run check:bundle`
