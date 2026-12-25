# Rust Server Port Design

**Status:** Confirmed 2026-12-24
**Consultation:** advise job 7e7aed21-2789-4fc2-899a-cea1581e6f6b (cc/opus) recommended contract-first; user chose layer by layer with an early rmcp spike. Full advice: C:/Users/ngosi/.refract/results/7e7aed21-2789-4fc2-899a-cea1581e6f6b.md

## Purpose

Port the Refract server (`server/`, 23,215 lines of Python source) and its backend library `coding-agent-cli` 0.3.0 (3,673 lines of Python) to Rust. The goals are performance (startup time, idle memory, job throughput) and reliability (type and concurrency guarantees in the scheduler and process handling).

## Users and Success Criteria

Users: everyone who runs `refract serve` through the Claude Code plugin, and the Refract maintainers.

Success criteria:

- The Rust server is a full drop-in replacement: same CLI arguments, MCP tool surface and schemas, HTTP API for the dashboard, SQLite schema 12, config v4, file locations, and served dashboard bundle.
- The black-box harness passes 100% against the Rust binary on Linux, Windows, and macOS.
- The Rust server meets numeric targets for startup time, idle memory, and job throughput. Phase 0 measures the Python baseline, and the targets are set from it.
- Users install prebuilt binaries. No Rust, Python, or uv is needed on user machines.

## Constraints, Invariants, and Non-Goals

Constraints and invariants:

- Every feature moves to Rust: MCP, HTTP API, dashboard serving, scheduler, boards, checkpoints, workspaces, quotas, insights, Telegram, notifications, installer, updater.
- The MCP server accepts every protocol version that `mcp` 2.3.0 accepts today, including `2026-07-28` and the older handshake versions.
- The MCP `io.modelcontextprotocol/tasks` extension behaves as in `server/src/refract/api/mcp/tasks.py`.
- CI passes on Linux, Windows, and macOS. Workers launch as argv lists with no shell.
- AGENTS.md invariants stay in force: versions change only through `scripts/bump_version.py` (add `server-rs/` version files to it), changelog bullets under `## Unreleased`, committed dashboard bundle, pinned docs in `plugin/tests/test-contracts.sh`, example config `server/config.v4.toml`, project checkout writes only on a checkpoint restore, credentials only in `env`.
- The Python server stays the shipped server until the switch gate passes.

Non-goals:

- No change to the React dashboard in `server/web/`, the plugin, or any external contract.
- No new features during the port.
- No database schema above 12 until one release after the switch.

## Chosen Approach

Parallel rewrite, layer by layer, bottom up. A Cargo workspace in `server-rs/` grows beside the Python server. Each phase ports one layer with Rust unit tests. A small rmcp spike in phase 0 tests the largest library risk early.

Rejected alternatives:

- Contract-first walking skeleton: earlier harness results, but the user prefers a clear layer order.
- Vertical slices without a skeleton: shared infrastructure is duplicated until it settles.
- Incremental port through PyO3: Python stays the host, which does not meet the single-binary install goal.
- Direct replacement: no period where both servers exist, highest risk.

## Architecture and Data Flow

Layout:

- `server-rs/Cargo.toml`: workspace root.
- `server-rs/crates/refract-agent-cli`: port of `coding_agent_cli`. Drivers for claude, codex, agy, and pi, plus the platform and transport code.
- `server-rs/crates/refract`: server binary and library. Modules follow the Python packages one to one (`config`, `store`, `runner`, `scheduling`, `api::mcp`, `api::http`, `telegram`, and the top-level modules). Each Rust module names the Python file it replaces.

Crates:

| Need | Crate |
|---|---|
| Async runtime | `tokio` |
| HTTP server and dashboard bundle | `axum`, `tower`, `rust-embed` |
| MCP server | `rmcp` with streamable HTTP |
| SQLite | `rusqlite` with `bundled`, one writer connection and pooled readers, `busy_timeout` set |
| Config | `serde`, `toml` |
| CLI | `clap` |
| Process tree kill | `process-wrap`, `windows-sys` Job Objects with `KILL_ON_JOB_CLOSE` |
| Notifications | `notify-rust` |
| Telegram and updater HTTP | `reqwest` with `rustls` |
| Self-update | `self-replace` |
| Logging | `tracing`, format matches `logging_setup.py` |

Data flow is unchanged: the plugin and the dashboard talk to one local daemon over MCP at `/mcp` and HTTP at `/api`. The daemon schedules jobs, launches worker CLIs through the agent-cli crate, and stores state in SQLite.

Phases:

| Phase | Content |
|---|---|
| 0 | Python performance baseline. Harness uses a `REFRACT_BIN` variable. rmcp spike for tasks, error shapes, and old protocol versions. |
| 1 | Cargo workspace, CI on 3 OSes, port of `coding_agent_cli` |
| 2 | Models and config v4 |
| 3 | Store: schema 12, migrations from v9 and v11, connection pool |
| 4 | Runner: processes, drivers, attempts, routing, checkpoints, workspaces |
| 5 | Scheduling: scheduler, hub, waiting, cancel, asks |
| 6 | MCP API with tasks |
| 7 | HTTP API, events, auth, dashboard serving |
| 8 | CLI, daemon control, worker `board` commands |
| 9 | Quotas, insights, Telegram, notifications, installer, updater |
| 10 | Full harness pass, performance targets, release binaries, switch |
| 11 | Python removal and move of `server-rs/` to `server/`, one release after the switch, in a follow-up plan |

## Errors and Edge Cases

- The Rust server returns the same error codes, `next_action` text, redaction, and response limits (30,000 characters and 9,000 UTF-8 bytes) as the Python server.
- A panic in a request handler becomes `internal_error` with a request ID. The daemon continues to run.
- Only one daemon uses a Refract home at a time. The Rust daemon uses the same lock and PID files and refuses to start while a Python daemon runs.

## Migration

1. The Rust binary uses the same home directory, `config.toml` v4, database schema 12, `mcp_token`, and results directory.
2. The switch release adds install scripts for Linux, macOS, and Windows that download the binary from the GitHub release.
3. In the switch release, the Python `refract update` installs the Rust binary and removes the `uv tool` install, so only one `refract` is on `PATH`.
4. For one release after the switch, the Rust server writes no schema above 12. A user can go back to the Python install command.
5. Design phase 11, in a follow-up plan after the switch release ships, deletes the Python code in `server/`, moves `server-rs/` to `server/`, and updates `AGENTS.md`, `scripts/bump_version.py`, CI, and the dashboard bundle path.

## Testing

- Each phase translates the Python tests of its modules into Rust unit tests where the behavior is observable. About 70% of the Python test lines test internals and serve as specification (estimate from the consultation).
- CI runs `cargo test`, `cargo clippy`, and `cargo fmt --check` on Linux, Windows, and macOS.
- The black-box harness (`tests/contract/`, `tests/e2e/`, and the tests converted with new fixtures) runs against Python and Rust through `REFRACT_BIN`. CI records the Rust pass rate after each phase.
- Harness files to change (from the consultation): `tests/contract/conftest.py`, `tests/contract/test_security.py`, contract tests that import internal constants, `tests/e2e/serve_seeded.py`, the Playwright config in `server/web`, and `tests/conftest.py` network isolation (Telegram and notifications need environment switches).
- The harness compares MCP and HTTP responses structurally with golden responses recorded from the Python server.
- Special tests: orphan grandchild processes on Windows, SQLite write load from parallel jobs, upgrade from a real Python home.
- Switch gate: 100% harness pass on 3 OSes and the phase 0 performance targets met.

## Risks and Open Questions

| Risk | Mitigation |
|---|---|
| rmcp cannot intercept one tool call to return a task, lacks cache hints, or differs in error shapes (unverified) | Phase 0 spike. If gaps exist, write a thin JSON-RPC layer on axum for `tasks/*` or contribute upstream. |
| Behavior parity: JSON key order, float format, error text | Golden responses from Python, structural comparison in the harness. |
| Windows grandchild processes escape the kill | Job Object with `KILL_ON_JOB_CLOSE` at spawn, orphan test. |
| SQLite `SQLITE_BUSY` under parallel jobs | One writer connection, pooled readers, `busy_timeout`, stress test. |
| clap output differs from argparse | Match text only where `plugin/tests/test-contracts.sh` or `server/CLI_ARGUMENTS.md` pin it. |
| Dual maintenance during the rewrite | Freeze Python features at the start of phase 5. New behavior lands first as a harness test. |
| Layer order hides parity defects until phases 6 to 10 | Harness pass rate per phase. Unit tests translated from Python per layer. |
| No crate gives WinRT notifications with the notifypy app identity (unverified) | Check in phase 9. Accept a different app identity if no contract pins it. |

Open questions: none.
