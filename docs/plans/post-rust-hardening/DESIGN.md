# Post Rust Hardening Design

**Context key:** `post-rust-hardening`
**Source backlog:** [`docs/plans/post-rust-release/PLAN.md`](../post-rust-release/PLAN.md), items B, C, D, E
**Base:** branch `main` at `027d46d chore(release): v5.0.10`
**Written:** 2026-12-27
**Status:** draft, waiting for user confirmation

## Goal

Close 4 backlog items from the Rust server port:

- **E.** Dependabot alert 51, the critical `vite` advisory.
- **C.** The unverified PID-reuse risk in `taskkill /T` on Windows.
- **B.** Three flaky tests.
- **D.** An independent quality review of the Rust server in 4 areas.

## Confirmed decisions

| Decision | Choice |
|---|---|
| B3, the golden `003_submit_ok` case | Close it. Item I removes the Python server. |
| Item D output | Review, then fix every correctness and security finding in this plan. Other findings become board debt with a named owner. |

## Findings that change the backlog

The backlog was written on 2026-12-25 against release `v5.0.8`. The base is now
`v5.0.10`. Five facts changed.

1. **The dashboard unit suite fails at the base.** `pnpm exec vitest run` exits 1
   with 6 failed tests in 2 files. Node 26.15.1 defines a global `localStorage`
   that is `undefined` without `--localstorage-file`. That global shadows the
   jsdom `localStorage`. `AGENTS.md` shows that CI runs the black-box tests and
   the Rust checks, not the dashboard checks, so CI does not see this.
   The backlog does not list this item. A plan cannot prove anything on a red
   baseline, so the first phase repairs it.
2. **B3 is already closed by code.** Commit `f516383` deleted `server/src`.
   `server/tests/harness.py:17` runs the Rust binary.
   `server-rs/crates/refract/src/runtime.rs:635-649` returns the job record from
   before dispatch. The backlog task "make the Python reply use the job from
   before dispatch" no longer applies. B3 needs evidence from the black-box
   suite and a written close, not a code change.
3. **The item C file list is stale.** `server/src/refract/runner/processes.py`
   does not exist. Commit `f516383` deleted it.
4. **The B1 line number is stale.** The test
   `telemetry_does_not_flush_pending_text` is at
   `server-rs/crates/refract/src/runner/invocation.rs:778`, not `:773`.
5. **Item D area 4 has no migration file.** No function moves a Python home
   directory. The area covers the store schema migrations and the config loader
   that reads a Python-written home.

## Baseline evidence

Measured on the base, on Windows 11, on 2026-12-27.

| Command | Result |
|---|---|
| `cargo fmt --manifest-path server-rs/Cargo.toml --check` | pass |
| `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings` | pass |
| `cargo test --manifest-path server-rs/Cargo.toml` | pass |
| `plugin/tests/run.sh` | pass, 78 pass, 0 fail |
| `pnpm run typecheck` | pass |
| `pnpm exec biome ci .` | pass, 120 files, 1 info |
| `pnpm run check:bundle` | pass, bundle current, 3 files |
| `pnpm exec vitest run` | **fail**, 6 failed, 626 passed |
| `uv run pytest -n auto -q` | running at the time of writing |
| `pnpm run e2e` | not measured |

## Approach

### 1. Repair the baseline

Make the jsdom `localStorage` and `sessionStorage` reach the tests again.
`server/web/vite.config.ts:19-29` already sets `environment: "jsdom"` and
`setupFiles: ["./src/test/setup.ts"]`. The setup file is the smallest place to
bind the globals to the jsdom window. The alternative, a rewrite of every test
to use `window.localStorage`, touches more files and does not stop the next
occurrence.

### 2. Item E, the vite advisory

Advisory GHSA-p4f5-76q4-ffq7, CVE-2026-140097. The vulnerable range is
`>= 7.0.0, < 7.3.8`. The first patched version is 7.3.8. The lockfile resolves
7.3.7 at `server/web/pnpm-lock.yaml:90-92`. The declared range at
`server/web/package.json:46` is `^7.2.2`, which already admits 7.3.8, so a
lockfile update should be enough. Vite builds the committed dashboard bundle, so
the phase rebuilds it and commits the result, per the `AGENTS.md` bundle
invariant.

The advisory names the development server. `server/web/vite.config.ts` sets no
`server` key, so the exposure of this project is not established. The phase
records that finding and still updates the package, because the alert is
critical and the update is cheap.

### 3. Item C, PID reuse in `taskkill /T`

Two code paths differ today.

- `server-rs/crates/refract-agent-cli/src/platform.rs:199-207` prefers
  `TerminateJobObject` for a tracked PID and falls back to `taskkill`.
  `platform.rs:320-352` assigns the child to a job with
  `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
- `server-rs/crates/refract/src/runner/processes.rs:314-316` has no job lookup
  and no creation-time check. It runs `taskkill /PID <id> /T /F` on a stored
  PID.

The backlog requires evidence first. The phase builds a Windows test that gives
`taskkill /T` a stored parent PID that Windows reused. The test result decides
the outcome:

- If `taskkill /T` ends the unrelated process, replace that path with a job
  object or a creation-time tree walk. Both dependencies already exist:
  `windows-sys` 0.61 with `Win32_System_JobObjects` at
  `server-rs/crates/refract-agent-cli/Cargo.toml:22`, and `process-wrap` 11.1.0
  with the `job-object` feature at `server-rs/crates/refract/Cargo.toml:22`.
- If it does not, record the result and close the item with no code change.

`server/tests/perf/measure.py:154-164` and `:222-237` hold the reference
creation-time check.

### 4. Item B, the flaky tests

- **B1.** `TEXT_FLUSH` at `invocation.rs:25` is 150 ms. The flush uses a real
  `tokio::time::sleep` at `invocation.rs:228-233`. `with_clock` at `:361-366`
  controls the threshold checks only, not that sleep. Confirm the cause with an
  artificial delay, then control the clock. The backlog forbids a longer
  timeout as the fix. `invocation.rs:898` shows the long `text_flush` pattern.
- **B2.** `server/web/e2e/mobile.spec.ts:109`, assertion at `:155`. The pill
  renders only when `behind` is true, at
  `server/web/src/components/TranscriptView.tsx:341-347`. `behind` is set in a
  layout effect at `:303-306`, and the effect re-follows the tail at `:308` when
  `following.current` is true. The scroll listener clears `following` at
  `:252-258`. Repeat the test under load, keep the Playwright trace, then decide
  whether the defect is in the test or in the dashboard.
- **B3.** Close it with evidence, as decided above.

### 5. Item D, the quality review

Four areas, each its own phase, each with a bounded file list. The files are
large, so each phase names its entry points instead of whole-file reading.

| Area | Primary files | Lines |
|---|---|---|
| 1. Process control | `runner/processes.rs`, `refract-agent-cli/src/platform.rs`, `refract-agent-cli/src/transport.rs`, `scheduling/cancellation.rs` | 905, 473, 1358, 337 |
| 2. Updater and installer | `updater.rs`, `installer.rs`, `scheduling/updates.rs` | 1459, 1066, 503 |
| 3. Authentication | `api/http/auth.rs`, `host_tokens.rs`, `daemon_control.rs`, `service.rs` | 334, 210, 454, 1496 |
| 4. Migrations | `store/schema.rs`, `store/schema_support.rs`, `store/database.rs` | 2778, 415, 2553 |

Area 1 depends on the item C phase, so the reviewer reads the final code.

Each area phase fixes every correctness and security finding. Every other
finding becomes a board debt row with a named owner.

## Invariants

- Change the version only through `scripts/bump_version.py`. This plan changes
  no version.
- Add each user-visible change to `## Unreleased` in `CHANGELOG.md`.
- Rebuild and commit `server-rs/crates/refract/dashboard` after any edit under
  `server/web/src` or any change to the Vite build.
- Keep every change portable across Linux, Windows, and macOS.
- Launch workers as argv lists, never through a shell string.
- Keep the phrases that `plugin/tests/test-contracts.sh` asserts.

## Out of scope

- Backlog items A, F, G, H, and I.
- Any Git commit, branch, or history change during the plan, except the one
  optional end commit.
- Any change to the released version number.

## Confirmed: the e2e suite

`pnpm run e2e` is not a `Final Checks` command and gets no baseline. It appears
only in the `Worker Checks` of Phase 2, the vite update, and Phase 5, the B2
flake. The run is long, so the plan does not repeat it at every gate.

## Confirmed: debt ownership

Every non-blocking finding from item D becomes a board debt row with the owner
`unassigned, next maintenance plan`. This plan fixes only the correctness and
security findings.

## Status

Confirmed. No open question remains.
