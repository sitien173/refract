# Rust Server Port Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `rust-server-port`
**Commit:** `feat(server-rs): port the Refract server to Rust and ship prebuilt binaries`

## Outcome & Scope

Build a Rust server in `server-rs/` that is a full drop-in replacement for the Python server in `server/`, prove parity with the black-box harness on Linux, Windows, and macOS, meet the performance targets, and ship it as prebuilt binaries in a switch release.

Preserved invariants: the CLI arguments, MCP tool surface and schemas, HTTP API, SQLite schema 12, config v4, file locations, and dashboard bundle stay the same. The AGENTS.md invariants stay in force. The Python server stays green and installable through Phase 20. From Phase 12 on, Python server features are frozen: a new behavior lands first as a harness test.

Out of scope:

- Deleting the Python server and moving `server-rs/` to `server/`. A follow-up plan does this one release after the switch release ships.
- Changes to `server/web/src` and the plugin skills.
- The 6 vitest failures at base in `server/web/src/components/UpdateBanner.test.tsx` and `server/web/src/views/LoginView.test.tsx` (`localStorage` is undefined). No phase uses `pnpm exec vitest run` as a check.
- Tests marked `live`.

Design phase to plan phase map: design 0 is plan 1 to 3, design 1 is plan 4 to 5, design 2 is plan 6, design 3 is plan 7 to 8, design 4 is plan 9 to 11, design 5 is plan 12, design 6 is plan 13, design 7 is plan 14 to 15, design 8 is plan 16, design 9 is plan 17 to 18, design 10 is plan 19 to 20, and design 11 is the follow-up plan.

Cargo commands do not exist at base, so they are Worker Checks only. The Coordinator also runs the Cargo Worker Checks of a phase during review.

## Baseline Evidence

Recorded 2026-12-24 on Windows 11, before any plan change:

- `cd server && uv run pytest -n auto -q`: 3601 passed, 12 skipped, 481.82 s.
- `bash plugin/tests/run.sh`: exit 1. `plugin/tests/test-contracts.sh` embedded Python calls `/bin/sh` (lines 26 and 31), and Windows Python raises `FileNotFoundError`. Phase 1 repairs it.
- `cd server/web && pnpm run typecheck`: pass.
- `cd server/web && pnpm exec biome ci .`: pass (1 info).
- `cd server/web && pnpm run check:bundle`: pass, "Dashboard bundle is current (3 files)".
- `cd server/web && pnpm run e2e`: 44 passed.
- `cd server/web && pnpm exec vitest run`: 6 failed, 623 passed. Out of scope, not used as a check.

## Performance Targets

The user set these targets on 2026-12-24, after Phase 2. Each target compares the median of 5 runs of `cd server && uv run python -m tests.perf.measure --runs 5` against the Rust binary with the baseline in `perf-baseline.json`, on the same machine.

| Metric | Python baseline median | Rust target |
|---|---|---|
| `startup_ms` | 6597.9 | <= 1000 |
| `idle_rss_mb` | 87.08 | <= 30 |
| `throughput_jobs_per_min` | 83.54 | >= 83.54 |

## Risks

- A user on an older Python version reaches Rust in two updates: the first `refract update` installs the switch release, and the second installs the Rust binary. Phase 20 documents this.
- Approach A finds parity defects late. Phases 13 to 16 run the harness against Rust to find them before Phase 19.

### Phase 1: Binary-agnostic harness and portable plugin tests

**Phase Request:** Make the Python black-box harness able to run against any `refract` executable named by the environment variable `REFRACT_BIN`, and make the plugin contract tests pass on Windows. When `REFRACT_BIN` is unset, every test runs against the Python server exactly as today.
**Goal:** `REFRACT_BIN` selects the server under test for `tests/contract/` and `tests/e2e/`, and `plugin/tests/run.sh` passes on Windows.
**Depends on:** none
**Invariants & Boundaries:** No change to `server/src/refract`. No test case is deleted or weakened: a case that needs Python internals keeps running under Python and is marked `python_only`, which skips it only when `REFRACT_BIN` is set. Out of scope: converting tests outside `tests/contract/`, `tests/e2e/`, and `tests/conftest.py`; the 6 vitest failures.
**Files:**
- Create: `server/tests/harness.py`
- Modify: `server/tests/conftest.py`
- Modify: `server/tests/contract/conftest.py`
- Modify: `server/tests/contract/test_security.py`
- Modify: `server/tests/contract/test_board_tools.py`
- Modify: `server/tests/contract/test_checkpoint_tool.py`
- Modify: `server/tests/contract/test_error_codes.py`
- Modify: `server/tests/contract/test_transcript.py`
- Modify: `server/tests/contract/test_host_jobs.py`
- Create: `server/tests/contract/test_harness.py`
- Modify: `server/tests/contract/test_structure.py`
- Modify: `server/tests/test_dashboard_api.py`
- Create: `server/tests/e2e/schema12.sql`
- Modify: `server/tests/e2e/serve_seeded.py`
- Modify: `server/tests/e2e/test_serve_seeded.py`
- Modify: `server/web/playwright.config.ts`
- Modify: `server/pyproject.toml`
- Modify: `plugin/tests/test-contracts.sh`
**Interfaces:**
- Creates: `server/tests/harness.py`: `def refract_command() -> list[str]` (returns `[REFRACT_BIN]`, with `.exe` added on Windows when missing, or the current Python `-c` launcher)
- Creates: `server/tests/harness.py`: `def kill_process_tree(pid: int) -> None` and `def process_group_kwargs() -> dict[str, Any]` (copies of the `refract.runner.processes` helpers)
- Creates: pytest marker `python_only` registered in `server/pyproject.toml`
**Tasks:**
1. Create `server/tests/harness.py` and change `doctor_command`, `ContractDaemon.start`, and `test_security.py` to use it. Replace imports of `refract` constants in the contract tests with literal values that equal the current constants, and add one Python-only test that asserts each literal still equals its constant.
2. Mark the in-process tests of `test_host_jobs.py` and any other contract case that imports `refract` internals as `python_only`. Register the marker and skip it in `server/tests/conftest.py` when `REFRACT_BIN` is set.
3. Change `tests/e2e/serve_seeded.py` to seed the database with `sqlite3` and the frozen schema 12 DDL in `tests/e2e/schema12.sql` (dumped from a database that the Python server creates), and to start the server with `refract_command()`. Keep checkpoint seeding equivalent. Keep `playwright.config.ts` working with and without `REFRACT_BIN`.
4. Make `plugin/tests/test-contracts.sh` portable: replace each `/bin/sh` path in its embedded Python with the `sh` that `shutil.which("sh")` finds, and fix any further Windows-only failure in that file so `bash plugin/tests/run.sh` exits 0 on Windows and Linux.
**Acceptance Criteria:**
- With `REFRACT_BIN` unset, `cd server && uv run pytest -n auto -q` reports at least 3601 passed and at most 12 skipped, plus the new tests.
- With `REFRACT_BIN` set to a missing path, `uv run pytest tests/contract -q` fails at daemon start with a message that names `REFRACT_BIN`.
- `grep -rn "from refract\|import refract" server/tests/contract server/tests/e2e` lists only lines in `python_only` tests or the literal-check test.
- `bash plugin/tests/run.sh` exits 0 on this Windows machine.
- `pnpm run e2e` passes 44 tests.
**Reviewer Checklist:**
- No assertion in a contract test became weaker; compare the diff case by case.
- `schema12.sql` equals the `sqlite_master` DDL of a fresh Python database.
- The `python_only` skip runs only when `REFRACT_BIN` is set.
- The plugin test fix changes only portability, not the asserted phrases.
**Worker Checks:**
- `cd server && uv run pytest tests/contract tests/e2e -n auto -q`
- `bash plugin/tests/run.sh`
- `cd server/web && pnpm run e2e`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`
- `cd server/web && pnpm run typecheck && pnpm exec biome ci . && pnpm run check:bundle && pnpm run e2e`

### Phase 2: Performance baseline and golden responses

**Phase Request:** Record the Python performance baseline and golden MCP and HTTP responses, both through tools that work with any server that `REFRACT_BIN` names.
**Goal:** A measurement tool, a recorded Python baseline, and a structural golden-response test that passes against the Python server.
**Depends on:** Phase 1
**Invariants & Boundaries:** No change to `server/src/refract`. The tools use only the public CLI, MCP, and HTTP interfaces and the fake CLIs in `server/tests/fixtures/fake_cli/` through `server/tests/launchers.py`. Out of scope: setting performance targets. After this phase, the Coordinator asks the user for the targets and writes them in `## Performance Targets`.
**Files:**
- Create: `server/tests/perf/__init__.py`
- Create: `server/tests/perf/measure.py`
- Create: `docs/plans/rust-server-port/perf-baseline.json`
- Create: `docs/plans/rust-server-port/perf-smoke.json`
- Create: `server/tests/golden/__init__.py`
- Create: `server/tests/golden/scenario.py`
- Create: `server/tests/golden/record.py`
- Create: `server/tests/golden/test_golden.py`
- Create: `server/tests/golden/responses/`
**Interfaces:**
- Uses: `server/tests/harness.py`: `refract_command()` from Phase 1
- Creates: `server/tests/perf/measure.py`: command line `python -m tests.perf.measure --runs N --out PATH` that writes JSON keys `startup_ms`, `idle_rss_mb`, `throughput_jobs_per_min`, each with `median` and `samples`, plus `server`, `os`, and `recorded_at`
- Creates: `server/tests/golden/test_golden.py`: comparison that ignores the values (not the presence or type) of IDs, timestamps, durations, paths, ports, and tokens
**Tasks:**
1. Write `measure.py`: startup time from process start to the first successful MCP `initialize` on `/mcp`, idle resident memory 60 s after startup, and throughput for 50 fake-CLI jobs submitted over MCP with `max_jobs = 8`. Run it 5 times against Python and write `docs/plans/rust-server-port/perf-baseline.json`.
2. Write `scenario.py` and `record.py`: one fixed scenario that calls every MCP tool (`list`, `submit`, `wait`, `cancel`, `answer`, `board_read`, `board_write`, `board_post`, `checkpoint`, `open_host_job`, `close_host_job`, `publish_progress`) with success and error cases, and every `/api` route that the dashboard in `server/web/src` calls. Save each response to `server/tests/golden/responses/`.
3. Write `test_golden.py` that replays the scenario against the server that `refract_command()` starts and compares each response structurally with the saved file.
**Acceptance Criteria:**
- `docs/plans/rust-server-port/perf-baseline.json` exists with 5 samples per metric from the Python server on this machine.
- `cd server && uv run pytest tests/golden -q` passes against Python.
- The golden responses cover each MCP tool in the scenario list and each `/api` route that `server/web/src` calls; the worker lists the routes in a `note` post.
**Reviewer Checklist:**
- The volatile-field rule does not hide a real difference, such as a missing key or a changed error `code`.
- The measurement starts and stops only the processes it launched.
**Worker Checks:**
- `cd server && uv run pytest tests/golden -q`
- `cd server && uv run python -m tests.perf.measure --runs 1 --out ../docs/plans/rust-server-port/perf-smoke.json`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 3: rmcp capability spike

**Phase Request:** Build a throwaway Rust MCP server with `rmcp` that tests each MCP capability the Refract server needs, and write the verdicts.
**Goal:** `server-rs/spikes/rmcp-tasks/FINDINGS.md` gives a verdict for each capability: supported, workaround (with the workaround), or gap.
**Depends on:** none
**Invariants & Boundaries:** The spike is a standalone Cargo package outside the later workspace members. It changes no other path. Out of scope: any production code.
**Files:**
- Create: `server-rs/spikes/rmcp-tasks/Cargo.toml`
- Create: `server-rs/spikes/rmcp-tasks/Cargo.lock`
- Create: `server-rs/spikes/rmcp-tasks/.gitignore`
- Create: `server-rs/spikes/rmcp-tasks/src/main.rs`
- Create: `server-rs/spikes/rmcp-tasks/probe.py`
- Create: `server-rs/spikes/rmcp-tasks/FINDINGS.md`
**Interfaces:**
- Creates: `server-rs/spikes/rmcp-tasks/FINDINGS.md`: one table row per capability with columns Capability, Verdict, Evidence; Phase 13 reads it
**Tasks:**
1. Read `server/src/refract/api/mcp/app.py` and `server/src/refract/api/mcp/tasks.py`. Build a server on `axum` with `rmcp` streamable HTTP at `/mcp` and one tool `wait` that returns a task through the `io.modelcontextprotocol/tasks` extension, with `tasks/get`, `tasks/update`, and `tasks/cancel`.
2. Test with `probe.py`, run by the Python client in `server/.venv`: the `2026-07-28` handshake and every older protocol version that `mcp` 2.3.0 accepts, stateful sessions (`stateless_http=False`) with SSE responses (`json_response=False`), bearer-token rejection, error codes `-32602` and `-32603`, tool error results with `isError: true`, and cache hints.
3. Write `FINDINGS.md` with the verdicts, the exact `rmcp` version, and the commands that produced the evidence.
**Acceptance Criteria:**
- `FINDINGS.md` has a verdict and evidence for each capability in task 2.
- `cargo run --manifest-path server-rs/spikes/rmcp-tasks/Cargo.toml` starts the spike server, and `probe.py` prints one PASS or FAIL line per capability.
**Reviewer Checklist:**
- Each verdict follows from probe output, not from the rmcp README alone.
- Each gap names a concrete workaround or marks the capability blocking.
**Worker Checks:**
- `cargo build --manifest-path server-rs/spikes/rmcp-tasks/Cargo.toml`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`

### Phase 4: Cargo workspace, CI, and version wiring

**Phase Request:** Create the Rust workspace with two crates, CI on Linux, Windows, and macOS, and add the crate versions to the version script.
**Goal:** `server-rs/` builds, tests, lints, and formats in CI on 3 OSes, and `scripts/bump_version.py` updates the crate versions.
**Depends on:** Phase 1, Phase 3
**Invariants & Boundaries:** Crate versions equal `server/pyproject.toml` (5.0.7). The workspace excludes `server-rs/spikes/`. Out of scope: any feature code.
**Files:**
- Create: `server-rs/Cargo.toml`
- Create: `server-rs/Cargo.lock`
- Create: `server-rs/rust-toolchain.toml`
- Create: `server-rs/crates/refract/Cargo.toml`
- Create: `server-rs/crates/refract/src/lib.rs`
- Create: `server-rs/crates/refract/src/main.rs`
- Create: `server-rs/crates/refract-agent-cli/Cargo.toml`
- Create: `server-rs/crates/refract-agent-cli/src/lib.rs`
- Create: `.github/workflows/server-rs.yml`
- Modify: `.gitignore`
- Modify: `scripts/bump_version.py`
- Modify: `server/tests/test_bump_version.py`
- Modify: `AGENTS.md`
**Interfaces:**
- Creates: crate `refract` (lib and bin `refract`) and crate `refract_agent_cli` (lib)
**Tasks:**
1. Create the workspace, toolchain pin `1.100.1`, and both crates with placeholder modules. The `refract` binary prints its version for `--version`.
2. Create `.github/workflows/server-rs.yml`: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` on `ubuntu-latest`, `windows-latest`, and `macos-latest`, triggered by `server-rs/**` and the workflow file.
3. Add both crate `Cargo.toml` version lines to `TARGETS` in `scripts/bump_version.py` and cover them in `test_bump_version.py`. Add a `server-rs/` section with its commands to `AGENTS.md`.
**Acceptance Criteria:**
- The three Worker Checks pass.
- `cargo run --manifest-path server-rs/Cargo.toml -p refract -- --version` prints `5.0.7`.
- `cd server && uv run pytest tests/test_bump_version.py -q` passes.
**Reviewer Checklist:**
- The version regex for `Cargo.toml` matches only the `[package]` version line.
- CI caches `server-rs/target` per OS.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 5: Port coding-agent-cli to refract-agent-cli

**Phase Request:** Port the Python library `coding_agent_cli` 0.3.0 (source: `server/.venv/Lib/site-packages/coding_agent_cli/`, 3,673 lines) to the crate `refract-agent-cli` with the same behavior for the claude, codex, agy, and pi CLIs.
**Goal:** `refract-agent-cli` launches each backend CLI, parses its event stream, and classifies its outcome exactly as the Python library does.
**Depends on:** Phase 4
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Event names, error codes, outcomes, and argv construction match the Python library value for value.
**Files:**
- Modify: `server-rs/crates/refract-agent-cli/src/lib.rs` (port of `coding_agent_cli/__init__.py`)
- Create: `server-rs/crates/refract-agent-cli/src/api.rs` (port of `coding_agent_cli/api.py`)
- Create: `server-rs/crates/refract-agent-cli/src/driver.rs` (port of `coding_agent_cli/driver.py`)
- Create: `server-rs/crates/refract-agent-cli/src/events.rs` (port of `coding_agent_cli/events.py`)
- Create: `server-rs/crates/refract-agent-cli/src/registry.rs` (port of `coding_agent_cli/registry.py`)
- Create: `server-rs/crates/refract-agent-cli/src/types.rs` (port of `coding_agent_cli/types.py`)
- Create: `server-rs/crates/refract-agent-cli/src/args.rs` (port of `coding_agent_cli/_args.py`)
- Create: `server-rs/crates/refract-agent-cli/src/classify.rs` (port of `coding_agent_cli/_classify.py`)
- Create: `server-rs/crates/refract-agent-cli/src/platform.rs` (port of `coding_agent_cli/_platform.py`)
- Create: `server-rs/crates/refract-agent-cli/src/transport.rs` (port of `coding_agent_cli/_transport.py`)
- Create: `server-rs/crates/refract-agent-cli/src/drivers/mod.rs` (port of `coding_agent_cli/_drivers/__init__.py`)
- Create: `server-rs/crates/refract-agent-cli/src/drivers/common.rs` (port of `coding_agent_cli/_drivers/_common.py`)
- Create: `server-rs/crates/refract-agent-cli/src/drivers/agy.rs` (port of `coding_agent_cli/_drivers/agy.py`)
- Create: `server-rs/crates/refract-agent-cli/src/drivers/claude.rs` (port of `coding_agent_cli/_drivers/claude.py`)
- Create: `server-rs/crates/refract-agent-cli/src/drivers/codex.rs` (port of `coding_agent_cli/_drivers/codex.py`)
- Create: `server-rs/crates/refract-agent-cli/src/drivers/pi.rs` (port of `coding_agent_cli/_drivers/pi.py`)
- Modify: `server-rs/crates/refract-agent-cli/Cargo.toml` (dependencies of the port)
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Creates: `refract_agent_cli::types`: `pub struct Request`, `pub struct RunResult` (Python `Result`), `pub enum ErrorCode`, `pub enum Outcome`, `pub struct Usage`, `pub struct Capabilities`, `pub struct Diagnostic`
- Creates: `refract_agent_cli::events`: `pub enum Event` with one variant per class in `events.py`
- Creates: `refract_agent_cli::driver`: `pub trait CliDriver`, `pub struct Launch`, `pub struct Facts`, `pub struct RequestError`
- Creates: `refract_agent_cli::api`: `pub async fn run(request: Request, registry: Option<&DriverRegistry>) -> Result<RunResult, RequestError>`, `pub fn stream(request: Request, registry: Option<&DriverRegistry>) -> EventStream`, `pub async fn check(backend: &str, registry: Option<&DriverRegistry>) -> Capabilities`
**Tasks:**
1. Port `types`, `events`, `driver`, `registry`, `_args`, and `_classify`.
2. Port `_platform` and `_transport`, including the Windows launch path and process-group handling.
3. Port the four drivers and `_common`. Translate the cases of `server/tests/test_drivers.py`, `server/tests/test_driver_boundary.py`, and `server/tests/test_transcript_fixtures.py` that exercise library behavior into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post. Use the fixtures in `server/tests/fixtures/usage/` and `server/tests/fixtures/fake_cli/`.
**Acceptance Criteria:**
- For each file in `server/tests/fixtures/usage/`, the Rust parser yields the same events and usage totals as the Python library; a test asserts this.
- A Rust test runs each fake CLI in `server/tests/fixtures/fake_cli/` that the Python tests use and gets the same outcome and error code.
- The Worker Checks pass on this machine.
**Reviewer Checklist:**
- Argv lists match the Python library for each backend and option.
- No shell launch anywhere.
- Non-UTF-8 and long-line output (`non_utf8.py`, `long_line.py`) behave as in Python.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract-agent-cli`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 6: Models, config v4, and logging

**Phase Request:** Port the shared models, the config package, and the logging setup.
**Goal:** The Rust config loader accepts and rejects exactly what the Python loader does, and the Rust log format matches.
**Depends on:** Phase 5
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. `server/config.v4.toml` loads and every key in it is read.
**Files:**
- Create: `server-rs/crates/refract/src/models.rs` (port of `server/src/refract/models.py`)
- Create: `server-rs/crates/refract/src/config/mod.rs` (port of `server/src/refract/config/__init__.py`)
- Create: `server-rs/crates/refract/src/config/catalog.rs` (port of `server/src/refract/config/catalog.py`)
- Create: `server-rs/crates/refract/src/config/inspection.rs` (port of `server/src/refract/config/inspection.py`)
- Create: `server-rs/crates/refract/src/config/load.rs` (port of `server/src/refract/config/load.py`)
- Create: `server-rs/crates/refract/src/config/models.rs` (port of `server/src/refract/config/models.py`)
- Create: `server-rs/crates/refract/src/config/profile_issues.rs` (port of `server/src/refract/config/profile_issues.py`)
- Create: `server-rs/crates/refract/src/config/reasoning.rs` (port of `server/src/refract/config/reasoning.py`)
- Create: `server-rs/crates/refract/src/logging_setup.rs` (port of `server/src/refract/logging_setup.py`)
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Creates: `refract::models`: `pub enum JobState`, `pub enum ErrorCode` (the API error codes), `pub struct ApiError { pub code: ErrorCode, pub message: String, pub next_action: String }`
- Creates: `refract::config`: `pub fn load_config(home: &Path) -> Result<Config, ConfigError>`, `pub struct Config`
- Creates: `refract::logging_setup`: `pub fn init_logging(config: &LoggingConfig, log_file: Option<&Path>) -> Result<LogGuard, LoggingError>`
**Tasks:**
1. Port `models.py` and the config package with `serde` and `toml`.
2. Translate the cases of `server/tests/test_config.py`, `server/tests/test_config_v4.py`, `server/tests/test_config_inspection.py`, and `server/tests/test_profile_issues.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
3. Port `logging_setup.py` with `tracing`. Translate the cases of `server/tests/test_logging.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- A Rust test loads `server/config.v4.toml` and fails if any key in the file is not read.
- For each invalid config case in the translated tests, the Rust error message equals the Python message.
- The Worker Checks pass.
**Reviewer Checklist:**
- Unknown-key handling matches `config/load.py`.
- Credential values in `env` never appear in logs or `Debug` output.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- config:: models:: logging_setup::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 7: Store core: schema 12, migrations, connection pool

**Phase Request:** Port the database core: schema creation, migrations from schema 9 and 11, schema support, board schema, health checks, and the connection pool.
**Goal:** The Rust store creates a schema 12 database identical to Python and migrates older databases the same way.
**Depends on:** Phase 6
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. The Rust store never writes a schema version above 12.
**Files:**
- Create: `server-rs/crates/refract/src/store/mod.rs` (port of `server/src/refract/store/__init__.py`)
- Create: `server-rs/crates/refract/src/store/database.rs` (port of `server/src/refract/store/database.py`)
- Create: `server-rs/crates/refract/src/store/pool.rs` (port of `server/src/refract/store/pool.py`)
- Create: `server-rs/crates/refract/src/store/schema.rs` (port of `server/src/refract/store/schema.py`)
- Create: `server-rs/crates/refract/src/store/schema_support.rs` (port of `server/src/refract/store/schema_support.py`)
- Create: `server-rs/crates/refract/src/store/schema_v9.rs` (port of `server/src/refract/store/schema_v9.py`)
- Create: `server-rs/crates/refract/src/store/schema_v11.rs` (port of `server/src/refract/store/schema_v11.py`)
- Create: `server-rs/crates/refract/src/store/schema_v12.rs` (port of `server/src/refract/store/schema_v12.py`)
- Create: `server-rs/crates/refract/src/store/board_schema.rs` (port of `server/src/refract/store/board_schema.py`)
- Create: `server-rs/crates/refract/src/store/health.rs` (port of `server/src/refract/store/health.py`)
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Creates: `refract::store::database`: `pub struct Database`; `impl Database { pub fn open(path: &Path) -> Result<Database, StoreError>; pub async fn read<T: Send + 'static>(&self, f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static) -> Result<T, StoreError>; pub async fn write<T: Send + 'static>(&self, f: impl FnOnce(&rusqlite::Transaction) -> rusqlite::Result<T> + Send + 'static) -> Result<T, StoreError> }`
- Creates: `refract::store::schema`: `pub const SCHEMA_VERSION: i64 = 12`
**Tasks:**
1. Port the schema and migration modules. Add a test that compares the `sqlite_master` DDL of a Rust-created database with `server/tests/e2e/schema12.sql`.
2. Port `pool.py` as one writer connection behind a channel plus pooled readers with WAL and `busy_timeout`, matching the pragmas in `store/pool.py` and `store/database.py`.
3. Translate the cases of `server/tests/store/test_schema.py`, `server/tests/test_database.py`, `server/tests/test_database_atomicity.py`, `server/tests/test_database_workers.py`, and `server/tests/scheduling/test_db_executor.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- The DDL comparison test passes.
- A Rust test migrates schema 9 and schema 11 fixture databases and gets the same final DDL and rows as Python; the worker records how the fixtures were made.
- The Worker Checks pass.
**Reviewer Checklist:**
- Every write runs in one transaction on the writer connection.
- Pragmas equal the Python values.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- store::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 8: Store tables: jobs, attempts, sessions, boards

**Phase Request:** Port the store modules that read and write the job, attempt, question, session, transcript, workspace, journal, title, and board tables.
**Goal:** Each Rust store function reads and writes the same rows and columns as its Python counterpart.
**Depends on:** Phase 7
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file.
**Files:**
- Create: `server-rs/crates/refract/src/store/jobs.rs` (port of `server/src/refract/store/jobs.py`)
- Create: `server-rs/crates/refract/src/store/attempts.rs` (port of `server/src/refract/store/attempts.py`)
- Create: `server-rs/crates/refract/src/store/questions.rs` (port of `server/src/refract/store/questions.py`)
- Create: `server-rs/crates/refract/src/store/sessions.rs` (port of `server/src/refract/store/sessions.py`)
- Create: `server-rs/crates/refract/src/store/transcripts.rs` (port of `server/src/refract/store/transcripts.py`)
- Create: `server-rs/crates/refract/src/store/workspaces.rs` (port of `server/src/refract/store/workspaces.py`)
- Create: `server-rs/crates/refract/src/store/journal.rs` (port of `server/src/refract/store/journal.py`)
- Create: `server-rs/crates/refract/src/store/job_titles.rs` (port of `server/src/refract/store/job_titles.py`)
- Create: `server-rs/crates/refract/src/store/boards.rs` (port of `server/src/refract/store/boards.py`)
- Create: `server-rs/crates/refract/src/store/board_claims.rs` (port of `server/src/refract/store/board_claims.py`)
- Create: `server-rs/crates/refract/src/store/board_views.rs` (port of `server/src/refract/store/board_views.py`)
- Create: `server-rs/crates/refract/src/store/database_boards.rs` (port of `server/src/refract/store/database_boards.py`)
- Modify: `server-rs/crates/refract/src/store/mod.rs`
- Modify: `server-rs/crates/refract/src/store/database.rs` (the `Database` facade methods of `server/src/refract/store/database.py` that call the Phase 8 modules)
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Uses: `refract::store::database::Database` from Phase 7
- Creates: one `pub async fn` per public Python function in each listed module, with the same name in snake case, taking `&Database` first
**Tasks:**
1. Port the job, attempt, question, session, and transcript modules.
2. Port the workspace, journal, job title, and board modules, and the remaining `Database` facade methods of `database.py` (for example `create_job`, `open_host_job`, `begin_attempt`, `finish_job`, `job_view`, `job_detail`, `read_stream`) as `impl Database` methods in `database.rs`.
3. Translate the cases of `server/tests/store/test_jobs.py`, `server/tests/store/test_attempts_questions.py`, `server/tests/store/test_boards.py`, `server/tests/store/test_journal.py`, `server/tests/store/test_transcripts.py`, `server/tests/store/test_workspaces_store.py`, and `server/tests/test_storage_v3.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- A Rust test writes rows through each module and a Python script reads them back through `refract.store` with equal values; the worker records the script in a `note` post.
- The Worker Checks pass.
**Reviewer Checklist:**
- Timestamps keep the Python format (`2026-12-22T19:30:49.787341+00:00`).
- JSON columns keep key order and number format.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- store::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 9: Runner process and driver layer

**Phase Request:** Port the runner modules that launch and stop worker processes and adapt `refract-agent-cli`: processes, drivers, invocation, instructions, tokens, outcomes, notify, and the agy catalog.
**Goal:** The Rust runner launches a worker with the same argv, environment, and permission flags as Python, and kills the whole process tree on every OS.
**Depends on:** Phase 8
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. On Windows, each worker is assigned at spawn to a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
**Files:**
- Create: `server-rs/crates/refract/src/runner/processes.rs` (port of `server/src/refract/runner/processes.py`)
- Create: `server-rs/crates/refract/src/runner/drivers.rs` (port of `server/src/refract/runner/drivers.py`)
- Create: `server-rs/crates/refract/src/runner/invocation.rs` (port of `server/src/refract/runner/invocation.py`)
- Create: `server-rs/crates/refract/src/runner/instructions.rs` (port of `server/src/refract/runner/instructions.py`)
- Create: `server-rs/crates/refract/src/runner/tokens.rs` (port of `server/src/refract/runner/tokens.py`)
- Create: `server-rs/crates/refract/src/runner/outcomes.rs` (port of `server/src/refract/runner/outcomes.py`)
- Create: `server-rs/crates/refract/src/runner/notify.rs` (port of `server/src/refract/runner/notify.py`)
- Create: `server-rs/crates/refract/src/runner/agy_catalog.rs` (port of `server/src/refract/runner/agy_catalog.py`)
- Create: `server-rs/crates/refract/src/runner/mod.rs`
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Uses: `refract_agent_cli::api` from Phase 5
- Creates: `refract::runner::processes`: `pub fn kill_process_tree(pid: u32)`, `pub async fn spawn_worker(argv: &[OsString], cwd: &Path, env: &HashMap<String, String>) -> std::io::Result<WorkerProcess>`
- Creates: `refract::runner::drivers`: `pub fn build_launch(target: &TargetConfig, request: &AttemptRequest) -> Result<Launch, ApiError>`
**Tasks:**
1. Port `processes.py` with `process-wrap` and Windows Job Objects. Add a test with `grandchild.py` and `spawn_and_sleep.py` that proves no grandchild survives a kill on this OS.
2. Port `drivers.py`, `invocation.py`, `instructions.py`, `tokens.py`, `outcomes.py`, `notify.py`, and `agy_catalog.py`.
3. Translate the cases of `server/tests/test_drivers.py`, `server/tests/test_driver_boundary.py`, `server/tests/test_agy_catalog.py`, `server/tests/test_agent_instructions.py`, `server/tests/runner/test_probe_ownership.py`, `server/tests/test_launchers.py`, and `server/tests/test_environment.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- The orphan test passes on this machine and runs in CI on 3 OSes.
- For each backend and permission mode in the translated tests, the Rust argv equals the Python argv.
- The Worker Checks pass.
**Reviewer Checklist:**
- Credentials appear only in the worker environment, never in argv or logs.
- Kill paths handle a process that already exited.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- runner::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 10: Job execution: attempts, routing, submission, recovery

**Phase Request:** Port the runner modules that run a job through its attempts: attempts, jobs, routing, targets, submission, recovery, replay, planning, stored plan, session scope, and projects.
**Goal:** A Rust job runs, retries, falls back, resumes, and records attempts with the same rules and records as Python.
**Depends on:** Phase 9
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Retry, fresh-session, fallback, and resume rules follow `server/README.md` sections "Retry Codes" and "Recovery and Routing" exactly.
**Files:**
- Create: `server-rs/crates/refract/src/runner/attempts.rs` (port of `server/src/refract/runner/attempts.py`)
- Create: `server-rs/crates/refract/src/runner/jobs.rs` (port of `server/src/refract/runner/jobs.py`)
- Create: `server-rs/crates/refract/src/runner/routing.rs` (port of `server/src/refract/runner/routing.py`)
- Create: `server-rs/crates/refract/src/runner/targets.rs` (port of `server/src/refract/runner/targets.py`)
- Create: `server-rs/crates/refract/src/runner/submission.rs` (port of `server/src/refract/runner/submission.py`)
- Create: `server-rs/crates/refract/src/runner/recovery.rs` (port of `server/src/refract/runner/recovery.py`)
- Create: `server-rs/crates/refract/src/runner/replay.rs` (port of `server/src/refract/runner/replay.py`)
- Create: `server-rs/crates/refract/src/runner/planning.rs` (port of `server/src/refract/runner/planning.py`)
- Create: `server-rs/crates/refract/src/runner/stored_plan.rs` (port of `server/src/refract/runner/stored_plan.py`)
- Create: `server-rs/crates/refract/src/runner/session_scope.rs` (port of `server/src/refract/runner/session_scope.py`)
- Create: `server-rs/crates/refract/src/runner/projects.rs` (port of `server/src/refract/runner/projects.py`)
- Modify: `server-rs/crates/refract/src/runner/mod.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server-rs/crates/refract/src/runner/agy_catalog.rs` (test-only: export the lock that guards the global catalog cache, no behavior change)
**Interfaces:**
- Uses: `refract::runner::processes` and `refract::runner::drivers` from Phase 9; `refract::store` from Phase 8; `refract::config::Config` from Phase 6
- Creates: `refract::runner::submission`: `pub async fn submit(ctx: &RunnerContext, request: SubmitRequest) -> Result<JobRecord, ApiError>`
- Creates: `refract::runner::jobs`: `pub async fn run_job(ctx: &RunnerContext, job_id: &str) -> JobOutcome`
**Tasks:**
1. Port routing, targets, projects, session scope, and submission.
2. Port attempts, jobs, recovery, replay, planning, and stored plan.
3. Translate the cases of `server/tests/runner/test_attempt_loop.py`, `server/tests/runner/test_phase_sessions.py`, `server/tests/runner/test_probe_ownership.py`, `server/tests/runner/test_project_root.py`, `server/tests/runner/test_replay.py`, `server/tests/runner/test_routing.py`, `server/tests/runner/test_session_lock.py`, `server/tests/runner/test_session_names.py`, `server/tests/test_planning.py`, `server/tests/test_submit_agents.py`, `server/tests/test_target_capacity.py`, `server/tests/test_worker_groups.py`, and the runner cases of `server/tests/test_execution.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- For each `failure_kind` value, a Rust test shows the same attempt sequence (`reason`, `target`, `state`) as the Python test it translates.
- The Worker Checks pass.
**Reviewer Checklist:**
- `replay_safe` and the single-resume rule match the tool contract.
- Session reuse keys equal `<slug>:phase:<N>` and `<slug>:phase:*` as in Python.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- runner::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 11: Checkpoints, phase workspaces, and board handoffs

**Phase Request:** Port checkpoints, phase workspaces, and board handoffs.
**Goal:** Rust checkpoints capture, diff, restore, and pull the same files with the same exclusions, and workspaces behave as in Python.
**Depends on:** Phase 10
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Refract writes into a project checkout only on a checkpoint restore that the Coordinator requests. Secret patterns listed in `server/README.md` section `[checkpoint]` are never captured.
**Files:**
- Create: `server-rs/crates/refract/src/checkpoints.rs` (port of `server/src/refract/checkpoints.py`)
- Create: `server-rs/crates/refract/src/runner/workspaces.rs` (port of `server/src/refract/runner/workspaces.py`)
- Create: `server-rs/crates/refract/src/board_handoffs.rs` (port of `server/src/refract/board_handoffs.py`)
- Modify: `server-rs/crates/refract/src/runner/mod.rs`
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Creates: `refract::checkpoints`: `pub async fn capture(project: &Path, policy: &CheckpointPolicy, label: &str, source: CaptureSource) -> Result<Checkpoint, ApiError>`, `pub async fn diff(...)`, `pub async fn restore(...)`, `pub async fn pull(...)` with the parameters of the Python functions
**Tasks:**
1. Port `checkpoints.py`, including the Git and non-Git file lists and the size limit that returns `checkpoint_too_large`.
2. Port `runner/workspaces.py` and `board_handoffs.py`.
3. Translate the cases of `server/tests/test_checkpoints.py`, `server/tests/test_checkpoint_sources.py`, `server/tests/test_workspaces.py`, `server/tests/test_workspace_prune.py`, `server/tests/test_handoffs.py`, `server/tests/test_board_wave.py`, and `server/tests/test_parallel_workspaces_e2e.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- A Rust test captures the same file set as Python for a Git and a non-Git fixture tree that contains every excluded pattern.
- The Worker Checks pass.
**Reviewer Checklist:**
- Restore writes only the paths the request names.
- Patch files match the Python format.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- checkpoints:: runner::workspaces board_handoffs::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 12: Scheduling and runtime

**Phase Request:** Port the scheduler, the event hub, waiting, cancellation, asks, progress, retention, updates, session asks, and the runtime that owns them. From this phase on, Python server features are frozen: a new behavior lands first as a harness test.
**Goal:** The Rust runtime admits, runs, waits on, cancels, and prunes jobs with the same rules as Python, under parallel load without `SQLITE_BUSY` errors.
**Depends on:** Phase 11
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Admission is FIFO up to `max_jobs`; jobs that share project, session, and agent run one at a time.
**Files:**
- Create: `server-rs/crates/refract/src/scheduling/mod.rs` (port of `server/src/refract/scheduling/__init__.py`)
- Create: `server-rs/crates/refract/src/scheduling/asks.rs` (port of `server/src/refract/scheduling/asks.py`)
- Create: `server-rs/crates/refract/src/scheduling/cancel.rs` (port of `server/src/refract/scheduling/cancel.py`)
- Create: `server-rs/crates/refract/src/scheduling/cancellation.rs` (port of `server/src/refract/scheduling/cancellation.py`)
- Create: `server-rs/crates/refract/src/scheduling/hub.rs` (port of `server/src/refract/scheduling/hub.py`)
- Create: `server-rs/crates/refract/src/scheduling/progress.rs` (port of `server/src/refract/scheduling/progress.py`)
- Create: `server-rs/crates/refract/src/scheduling/retention.rs` (port of `server/src/refract/scheduling/retention.py`)
- Create: `server-rs/crates/refract/src/scheduling/scheduler.rs` (port of `server/src/refract/scheduling/scheduler.py`)
- Create: `server-rs/crates/refract/src/scheduling/session_asks.rs` (port of `server/src/refract/scheduling/session_asks.py`)
- Create: `server-rs/crates/refract/src/scheduling/updates.rs` (port of `server/src/refract/scheduling/updates.py`)
- Create: `server-rs/crates/refract/src/scheduling/waiting.rs` (port of `server/src/refract/scheduling/waiting.py`)
- Create: `server-rs/crates/refract/src/runtime.rs` (port of `server/src/refract/runtime.py`)
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
**Interfaces:**
- Uses: `refract::runner` from Phases 9 to 11
- Creates: `refract::runtime`: `pub struct Runtime`; `impl Runtime { pub async fn start(config: Config, home: PathBuf) -> Result<Arc<Runtime>, ApiError>; pub async fn shutdown(&self); pub async fn wait(&self, job_ids: &[String], timeout: Duration) -> Result<WaitResult, ApiError> }`
**Tasks:**
1. Port the scheduler, hub, waiting, cancel, and cancellation modules and `runtime.py`.
2. Port asks, session asks, progress, retention, and updates.
3. Translate the cases of every file in `server/tests/scheduling/`, `server/tests/test_scheduler.py`, `server/tests/test_retention.py`, `server/tests/test_runtime.py`, `server/tests/test_runtime_v3.py`, `server/tests/test_ask.py`, `server/tests/test_shutdown.py`, `server/tests/test_async_workers.py`, and the 36 Runtime cases of `server/tests/test_execution.py` that Phase 10 deferred (Phase 10 debt) into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post. Add a stress test: 32 parallel fake-CLI jobs with `max_jobs = 8` finish with no `SQLITE_BUSY` error.
**Acceptance Criteria:**
- The stress test passes 5 runs in a row on this machine.
- The Worker Checks pass.
**Reviewer Checklist:**
- Shutdown leaves no running worker and marks interrupted jobs as Python does.
- Hub overflow behavior matches `server/tests/scheduling/test_hub_overflow.py`.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- scheduling:: runtime::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 13: MCP API and minimal serve command

**Phase Request:** Port the MCP API with every tool, the tasks extension, auth, and response limits, plus a minimal `refract serve` and `refract doctor` so the contract harness runs against Rust. Use the verdicts in `server-rs/spikes/rmcp-tasks/FINDINGS.md`; for a gap, use the workaround it names.
**Goal:** `tests/contract/` passes against the Rust binary, except cases that need a CLI subcommand other than `serve` and `doctor`.
**Depends on:** Phase 12, Phase 2
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Tool names, parameters, schemas, descriptions, error codes, and response limits (30,000 characters and 9,000 UTF-8 bytes) equal Python. Every protocol version that `mcp` 2.3.0 accepts stays accepted.
**Files:**
- Create: `server-rs/crates/refract/src/api/mod.rs` (port of `server/src/refract/api/__init__.py`)
- Create: `server-rs/crates/refract/src/api/mcp/mod.rs` (port of `server/src/refract/api/mcp/__init__.py`)
- Create: `server-rs/crates/refract/src/api/mcp/app.rs` (port of `server/src/refract/api/mcp/app.py`)
- Create: `server-rs/crates/refract/src/api/mcp/board.rs` (port of `server/src/refract/api/mcp/board.py`)
- Create: `server-rs/crates/refract/src/api/mcp/board_checkpoint.rs` (port of `server/src/refract/api/mcp/board_checkpoint.py`)
- Create: `server-rs/crates/refract/src/api/mcp/checkpoint_patch.rs` (port of `server/src/refract/api/mcp/checkpoint_patch.py`)
- Create: `server-rs/crates/refract/src/api/mcp/host_jobs.rs` (port of `server/src/refract/api/mcp/host_jobs.py`)
- Create: `server-rs/crates/refract/src/api/mcp/listing.rs` (port of `server/src/refract/api/mcp/listing.py`)
- Create: `server-rs/crates/refract/src/api/mcp/progress_validation.rs` (port of `server/src/refract/api/mcp/progress_validation.py`)
- Create: `server-rs/crates/refract/src/api/mcp/responses.rs` (port of `server/src/refract/api/mcp/responses.py`)
- Create: `server-rs/crates/refract/src/api/mcp/structured.rs` (port of `server/src/refract/api/mcp/structured.py`)
- Create: `server-rs/crates/refract/src/api/mcp/tasks.rs` (port of `server/src/refract/api/mcp/tasks.py`)
- Create: `server-rs/crates/refract/src/api/mcp/tools.rs` (port of `server/src/refract/api/mcp/tools.py`)
- Create: `server-rs/crates/refract/src/host_tokens.rs` (port of `server/src/refract/host_tokens.py`)
- Create: `server-rs/crates/refract/src/service.rs` (port of `server/src/refract/service.py`)
- Modify: `server-rs/crates/refract/src/main.rs`
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server/tests/test_mcp_auth.py`
- Modify: `server/tests/api/test_mcp_tasks.py`
- Modify: `server/tests/test_mcp_schema_contract.py`
- Modify: `server/tests/contract/test_board_tools.py`
- Modify: `server/tests/contract/test_checkpoint_tool.py`
**Interfaces:**
- Uses: `refract::runtime::Runtime` from Phase 12; `FINDINGS.md` from Phase 3; `refract_command()` and `python_only` from Phase 1
- Creates: `refract::api::mcp::app`: `pub fn mcp_router(runtime: Arc<Runtime>) -> axum::Router`
- Creates: `refract::service`: `pub async fn serve(config: Config, host: IpAddr, port: u16) -> Result<(), ApiError>` (MCP mount now; dashboard in Phase 14)
- Creates: CLI `refract serve --host H --port P --log-file F` and `refract doctor` with the Python argument names
**Tasks:**
1. Port the MCP tools, responses, structured output, listing, board, checkpoint, host-job, and progress modules.
2. Port `app.py` and `tasks.py` with auth, the error boundary that turns a handler panic into `internal_error` with a request ID, and host tokens. Port the MCP part of `service.py` and the `serve` and `doctor` subcommands.
3. Convert `server/tests/test_mcp_auth.py`, `server/tests/api/test_mcp_tasks.py`, `server/tests/test_mcp_schema_contract.py`, `server/tests/contract/test_board_tools.py`, and `server/tests/contract/test_checkpoint_tool.py` to start the server through `refract_command()` (the two contract files run the Python runtime in process and are `python_only` since Phase 1); mark cases that need internals `python_only`. Translate the cases of `server/tests/api/test_responses.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- `tests/contract/`, the three converted files, and `tests/golden/` (MCP part) pass against Rust; the worker lists each remaining failure and the phase that owns it.
- The same files still pass under Python.
- The Worker Checks pass.
**Reviewer Checklist:**
- Tool descriptions are byte-identical to Python.
- Bearer-token checks run before any tool code.
- A panic test proves the daemon keeps running.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- api::mcp:: service::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server && REFRACT_BIN="$PWD/../server-rs/target/debug/refract" uv run pytest tests/contract tests/golden tests/test_mcp_auth.py tests/api/test_mcp_tasks.py tests/test_mcp_schema_contract.py -n auto -q`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 14: HTTP core, events, auth, and dashboard serving

**Phase Request:** Port the dashboard HTTP core: auth, common state, routes, events, overview, repos, and actions, and serve the committed dashboard bundle from `server/src/refract/dashboard_static/app` embedded with `rust-embed`.
**Goal:** The dashboard loads and its Playwright suite passes against the Rust server.
**Depends on:** Phase 13
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Routes, status codes, JSON shapes, CSRF rules, and auth equal Python. The bundle is embedded, not rebuilt.
**Files:**
- Create: `server-rs/crates/refract/src/api/http/mod.rs` (port of `server/src/refract/api/http/__init__.py`)
- Create: `server-rs/crates/refract/src/api/http/auth.rs` (port of `server/src/refract/api/http/auth.py`)
- Create: `server-rs/crates/refract/src/api/http/common.rs` (port of `server/src/refract/api/http/common.py`)
- Create: `server-rs/crates/refract/src/api/http/routes.rs` (port of `server/src/refract/api/http/routes.py`)
- Create: `server-rs/crates/refract/src/api/http/events.rs` (port of `server/src/refract/api/http/events.py`)
- Create: `server-rs/crates/refract/src/api/http/overview.rs` (port of `server/src/refract/api/http/overview.py`)
- Create: `server-rs/crates/refract/src/api/http/repos.rs` (port of `server/src/refract/api/http/repos.py`)
- Create: `server-rs/crates/refract/src/api/http/actions.rs` (port of `server/src/refract/api/http/actions.py`)
- Modify: `server-rs/crates/refract/src/service.rs`
- Modify: `server-rs/crates/refract/src/api/mod.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server/tests/api/test_http_auth.py`
- Modify: `server/tests/api/test_http_csrf_drain.py`
- Modify: `server/tests/api/test_http_events.py`
- Modify: `server/tests/api/test_http_output.py`
**Interfaces:**
- Uses: `refract::service::serve` from Phase 13
- Creates: `refract::api::http::routes`: `pub fn dashboard_router(state: DashboardState) -> axum::Router`
**Tasks:**
1. Port auth, common, routes, events, and the bundle serving.
2. Port overview, repos, and actions.
3. Convert the four listed `server/tests/api/` files to black-box form with `refract_command()`; mark cases that need internals `python_only`. Translate the cases of `server/tests/test_dashboard_repos.py` and `server/tests/test_dashboard.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- `REFRACT_BIN="$PWD/../../server-rs/target/debug/refract" pnpm run e2e` in `server/web` passes 44 tests.
- The converted files and `tests/golden/` (HTTP core routes) pass against Rust and Python.
- The Worker Checks pass.
**Reviewer Checklist:**
- Server-sent events keep the Python event names and keep-alive timing.
- No route serves files outside the embedded bundle.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- api::http::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server && REFRACT_BIN="$PWD/../server-rs/target/debug/refract" uv run pytest tests/api/test_http_auth.py tests/api/test_http_csrf_drain.py tests/api/test_http_events.py tests/api/test_http_output.py tests/golden -n auto -q`
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server/web && REFRACT_BIN="$PWD/../../server-rs/target/debug/refract" pnpm run e2e`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`
- `cd server/web && pnpm run typecheck && pnpm exec biome ci . && pnpm run check:bundle && pnpm run e2e`

### Phase 15: HTTP boards, steps, insights, and ask routes

**Phase Request:** Port the remaining dashboard routes: boards, board worker, steps, insights, ask, and session ask.
**Goal:** Every dashboard route that `server/web/src` calls works against Rust with the Python shapes.
**Depends on:** Phase 14
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file.
**Files:**
- Create: `server-rs/crates/refract/src/api/http/boards.rs` (port of `server/src/refract/api/http/boards.py`)
- Create: `server-rs/crates/refract/src/api/http/board_worker.rs` (port of `server/src/refract/api/http/board_worker.py`)
- Create: `server-rs/crates/refract/src/api/http/steps.rs` (port of `server/src/refract/api/http/steps.py`)
- Create: `server-rs/crates/refract/src/api/http/insights.rs` (port of `server/src/refract/api/http/insights.py`)
- Create: `server-rs/crates/refract/src/api/http/ask.rs` (port of `server/src/refract/api/http/ask.py`)
- Create: `server-rs/crates/refract/src/api/http/session_ask.rs` (port of `server/src/refract/api/http/session_ask.py`)
- Modify: `server-rs/crates/refract/src/api/http/mod.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server/tests/api/test_http_boards.py`
- Modify: `server/tests/api/test_http_board_jobs.py`
- Modify: `server/tests/api/test_http_board_worker.py`
- Modify: `server/tests/api/test_http_from_job.py`
- Modify: `server/tests/api/test_http_session_ask.py`
- Modify: `server/tests/test_dashboard_api.py`
**Interfaces:**
- Uses: `refract::api::http::routes::dashboard_router` from Phase 14
**Tasks:**
1. Port boards, board worker, and steps.
2. Port insights, ask, and session ask. Translate the cases of `server/tests/test_steps.py` and `server/tests/test_insights.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
3. Convert the five listed `server/tests/api/` files and `server/tests/test_dashboard_api.py` to black-box form; mark cases that need internals `python_only`.
**Acceptance Criteria:**
- The six converted files and all of `tests/golden/` pass against Rust and Python.
- The Worker Checks pass.
**Reviewer Checklist:**
- Insight series and time zones match the definitions in `server/README.md` section "Stats".
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- api::http::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server && REFRACT_BIN="$PWD/../server-rs/target/debug/refract" uv run pytest tests/api tests/test_dashboard_api.py tests/golden -n auto -q`
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server/web && REFRACT_BIN="$PWD/../../server-rs/target/debug/refract" pnpm run e2e`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`
- `cd server/web && pnpm run typecheck && pnpm exec biome ci . && pnpm run check:bundle && pnpm run e2e`

### Phase 16: Full CLI and daemon control

**Phase Request:** Port the full `refract` CLI, daemon control, and watch, so every subcommand and flag in `server/CLI_ARGUMENTS.md` works, including the worker `board` subcommands (`prompt`, `context`, `post`, `handoff`, `pull`, `diff`, `read`), `ask`, `update-steps`, `workspace prune`, `status`, and `watch`.
**Goal:** Every CLI subcommand behaves as in Python, and the text that `plugin/tests/test-contracts.sh` or `server/CLI_ARGUMENTS.md` pins is identical.
**Depends on:** Phase 15
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Exit codes equal Python. Help and error text differ only where nothing pins them.
**Files:**
- Create: `server-rs/crates/refract/src/cli.rs` (port of `server/src/refract/cli.py`)
- Create: `server-rs/crates/refract/src/daemon_control.rs` (port of `server/src/refract/daemon_control.py`)
- Create: `server-rs/crates/refract/src/watch.rs` (port of `server/src/refract/watch.py`)
- Modify: `server-rs/crates/refract/src/main.rs`
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server/tests/test_daemon_control.py`
- Modify: `server/tests/test_cli_reports.py`
- Modify: `server/tests/test_board_cli.py`
- Modify: `server/tests/test_smoke.py`
- Modify: `server/tests/test_workspace_cli.py`
**Interfaces:**
- Uses: everything from Phases 6 to 15
- Creates: `refract::cli`: `pub fn main() -> std::process::ExitCode`
**Tasks:**
1. Port `cli.py` with `clap`, matching every subcommand, flag, default, and exit code in `server/CLI_ARGUMENTS.md`.
2. Port `daemon_control.py` and `watch.py`, including the lock and PID files, so Rust refuses to start while a Python daemon runs on the same home.
3. Convert the five listed test files to black-box form; mark cases that need internals `python_only`. Translate the cases of `server/tests/test_main_entry.py` and `server/tests/test_watch.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
**Acceptance Criteria:**
- The converted files and `tests/contract/` pass fully against Rust and Python.
- A test starts a Python daemon, then shows that the Rust `refract serve` on the same `REFRACT_HOME` exits with the Python error text.
- The Worker Checks pass.
**Reviewer Checklist:**
- Each pinned phrase in `plugin/tests/test-contracts.sh` is checked against Rust output.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- cli:: daemon_control:: watch::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server && REFRACT_BIN="$PWD/../server-rs/target/debug/refract" uv run pytest tests/contract tests/test_daemon_control.py tests/test_cli_reports.py tests/test_board_cli.py tests/test_smoke.py tests/test_workspace_cli.py -n auto -q`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 17: Quotas, Telegram, notifications, and channel

**Phase Request:** Port quotas, desktop notifications, the channel relay, and the Telegram bot and relay. Give the harness a way to run both servers with no network and no desktop notification.
**Goal:** Quotas, Telegram, notifications, and the channel behave as in Python, and the harness never reaches the network.
**Depends on:** Phase 16
**Invariants & Boundaries:** Python server code changes only to add the harness switches; no other Python behavior changes. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Telegram uses the Bot API over `reqwest` with `rustls`. Each new environment switch exists in both servers and is documented in `server/README.md` section "Environment variables".
**Files:**
- Create: `server-rs/crates/refract/src/quotas.rs` (port of `server/src/refract/quotas.py`)
- Create: `server-rs/crates/refract/src/notifications.rs` (port of `server/src/refract/notifications.py`)
- Create: `server-rs/crates/refract/src/channel.rs` (port of `server/src/refract/channel.py`)
- Create: `server-rs/crates/refract/src/telegram/mod.rs` (port of `server/src/refract/telegram/__init__.py`)
- Create: `server-rs/crates/refract/src/telegram/bot.rs` (port of `server/src/refract/telegram/bot.py`)
- Create: `server-rs/crates/refract/src/telegram/relay.rs` (port of `server/src/refract/telegram/relay.py`)
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server/src/refract/notifications.py`
- Modify: `server/src/refract/telegram/bot.py`
- Modify: `server/tests/harness.py`
- Modify: `server/README.md`
- Modify: `server-rs/crates/refract/src/cli.rs` (the `channel` command and the bot token)
- Modify: `server-rs/crates/refract/src/service.rs` (wire the quota monitor, the notifiers, and the relay into `serve`)
- Modify: `server-rs/crates/refract/src/runtime.rs` (pass a relay that needs the session ask registry; catalog reload of the quota interval)
- Modify: `server-rs/crates/refract/src/api/http/common.rs` (the quota monitor seam)
- Modify: `server/tests/contract/conftest.py` (set the harness switches)
- Create: `server/tests/contract/test_outbound.py` (outbound connections and the bot token, for both servers)
- Modify: `server/tests/test_notifications.py`, `server/tests/telegram/test_bot.py` (one case for each new switch)
- Modify: `server/tests/e2e/serve_seeded.py`, `server/tests/perf/measure.py` (use the shared switches)
- Modify: `server/tests/contract/test_questions.py` (longer wait limit under load)
- Modify: `server-rs/crates/refract/src/api/http/mod.rs`, `server-rs/crates/refract/src/runner/jobs.rs`, `server-rs/crates/refract/src/runner/recovery.rs`, `server-rs/crates/refract/src/scheduling/updates.rs` (comments only)
**Interfaces:**
- Creates: `refract::quotas`, `refract::notifications`, `refract::channel`, `refract::telegram` with one `pub` function per public Python function
**Tasks:**
1. Port `quotas.py`. Translate the cases of `server/tests/test_quotas.py` with the fixtures in `server/tests/fixtures/quotas/` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
2. Port `notifications.py` with `notify-rust` and `channel.py`. Record in a `note` post whether the Windows app identity matches `notifypy`.
3. Port the Telegram package. Translate the cases of every file in `server/tests/telegram/`, `server/tests/test_notifications.py`, and `server/tests/test_channel.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post. Add the harness switches to both servers and to `server/tests/harness.py`.
**Acceptance Criteria:**
- Quota parsing of each file in `server/tests/fixtures/quotas/` gives the same values in Rust and Python.
- With the harness switches set, a contract run against either server makes no outbound connection; the worker states how this was checked.
- The Worker Checks pass.
**Reviewer Checklist:**
- The Telegram token never appears in logs, job records, or errors.
- The README change keeps every phrase that `plugin/tests/test-contracts.sh` pins.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- quotas:: notifications:: channel:: telegram::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cd server && uv run pytest tests/telegram tests/test_notifications.py tests/test_channel.py -q`
- `bash plugin/tests/run.sh`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 18: Installer and updater for binary releases

**Phase Request:** Port the installer and the updater. The Rust updater downloads the release binary for the current platform from GitHub releases and replaces itself with `self-replace`.
**Goal:** `refract install`, `refract uninstall`, `refract update`, and `refract update --check` work in Rust with the release asset names below.
**Depends on:** Phase 17
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Release asset name: `refract-<version>-<target-triple>.tar.gz` on Linux and macOS, `refract-<version>-<target-triple>.zip` on Windows, each with a `.sha256` file. The updater checks the SHA-256 before it replaces the binary.
**Files:**
- Create: `server-rs/crates/refract/src/installer.rs` (port of `server/src/refract/installer.py`)
- Create: `server-rs/crates/refract/src/updater.rs` (port of `server/src/refract/updater.py`)
- Modify: `server-rs/crates/refract/src/cli.rs`
- Modify: `server-rs/crates/refract/src/lib.rs`
- Modify: `server-rs/crates/refract/Cargo.toml`
- Modify: `server-rs/Cargo.lock`
- Modify: `server-rs/crates/refract/src/service.rs` (wire the update source into `serve`)
- Modify: `server-rs/crates/refract/src/runner/processes.rs`, `server-rs/crates/refract/src/runner/agy_catalog.rs` (share the captured run with a timeout)
- Modify: `server-rs/crates/refract/src/api/http/overview.rs` (a race in one test)
**Interfaces:**
- Creates: release asset naming contract above; Phases 19 and 20 use it
- Creates: `refract::updater::Updater`: `pub fn check_release(&self) -> ReleaseCheck`, `pub fn apply(&self, release: &Release) -> Result<(), String>`. Both block. Each archive holds the binary at its root, as `refract` or `refract.exe`. The `.sha256` file has the `sha256sum` format.
**Tasks:**
1. Port `installer.py`. Translate the cases of `server/tests/test_installer.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
2. Port `updater.py` for binary assets with checksum checks and self-replacement, including the Windows case of a running binary. Translate the cases of `server/tests/test_updater.py` and `server/tests/test_update_notifier.py` into Rust tests in the same modules (`#[cfg(test)]`) where the behavior is observable. Record each untranslated case and its reason in a `note` post.
3. Add a Rust test against a local HTTP server that serves a fake release, which proves a checksum mismatch leaves the binary unchanged.
**Acceptance Criteria:**
- The checksum-mismatch test passes.
- `refract update --check` with `REFRACT_NO_UPDATE_CHECK=1` makes no network call, as in Python.
- The Worker Checks pass.
**Reviewer Checklist:**
- The updater never runs a downloaded file before the checksum check.
- The installer writes only the paths the Python installer writes.
**Worker Checks:**
- `cargo test --manifest-path server-rs/Cargo.toml -p refract -- installer:: updater::`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`

### Phase 19: Full harness pass, performance targets, and release binaries

**Phase Request:** Make the full black-box harness pass against Rust on Linux, Windows, and macOS in CI, meet the performance targets in the `## Performance Targets` section of this plan, and build release binaries with the Phase 18 asset names.
**Goal:** The switch gate holds: 100% harness pass on 3 OSes and the performance targets met.
**Depends on:** Phase 18, Phase 2
**Invariants & Boundaries:** Python server code in `server/src/refract` stays unchanged and green. Rust code follows `CONTRIBUTING.md` where it applies, uses no `unsafe` outside Windows process code, and launches workers as argv lists with no shell. Each Rust module starts with a `//!` line that names the Python file it ports. Out of scope: features or behavior not in the Python file. Fixes go into `server-rs/`; a harness change must keep the test passing under Python.
**Files:**
- Modify: `server-rs/` (fixes found by the harness)
- Modify: `.github/workflows/server-rs.yml`
- Modify: `.github/workflows/release.yml`
- Create: `docs/plans/rust-server-port/perf-rust.json`
- Create: `server/tests/test_upgrade_home.py`
- Create: `scripts/package_release.sh`
**Interfaces:**
- Uses: `server/tests/perf/measure.py` from Phase 2; asset names from Phase 18
**Tasks:**
1. Add a CI job to `server-rs.yml` that builds the release binary and runs `tests/contract`, `tests/e2e`, `tests/golden`, and every converted test file under `REFRACT_BIN` on 3 OSes, plus `pnpm run e2e` against Rust. Fix each failure.
2. Create `test_upgrade_home.py`: run the Python server on a home, create jobs, boards, and checkpoints, stop it, start the Rust server on the same home, and check that every record is readable and no schema change happened.
3. Measure Rust with `measure.py --runs 5` into `perf-rust.json` and compare with `## Performance Targets`. Add a release job to `release.yml` that builds and uploads the binaries and `.sha256` files for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `x86_64-apple-darwin`, and `aarch64-apple-darwin`.
**Acceptance Criteria:**
- The harness job passes on 3 OSes in CI with 0 failures and no skip other than `python_only`.
- Each metric in `perf-rust.json` meets its target in `## Performance Targets`.
- `test_upgrade_home.py` passes on this machine.
**Reviewer Checklist:**
- No harness test was skipped, deleted, or weakened to reach the pass.
- The release job runs only on tags, as today.
**Worker Checks:**
- `cargo build --manifest-path server-rs/Cargo.toml -p refract && cd server && REFRACT_BIN="$PWD/../server-rs/target/debug/refract" uv run pytest tests/contract tests/e2e tests/golden tests/api tests/test_dashboard_api.py tests/test_mcp_auth.py tests/test_mcp_schema_contract.py tests/test_daemon_control.py tests/test_cli_reports.py tests/test_board_cli.py tests/test_smoke.py tests/test_workspace_cli.py tests/test_upgrade_home.py -n auto -q`
- `cargo test --manifest-path server-rs/Cargo.toml`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`
- `cd server/web && pnpm run typecheck && pnpm exec biome ci . && pnpm run check:bundle && pnpm run e2e`

### Phase 20: Switch release

**Phase Request:** Make the Rust binary the shipped server: install scripts, a Python updater that installs the Rust binary and removes the `uv tool` install, docs, changelog, and AGENTS.md. Keep the Python install command working for this release.
**Goal:** A new user installs Refract with one install script, and an existing Python user moves to Rust with `refract update`.
**Depends on:** Phase 19
**Invariants & Boundaries:** The Python server stays in `server/` and installable for one release. The Rust server writes no schema above 12. Pinned doc phrases stay intact. Versions change only through `scripts/bump_version.py`. Out of scope: deleting Python, which a follow-up plan does after this release ships.
**Files:**
- Create: `scripts/install.sh`
- Create: `scripts/install.ps1`
- Modify: `server/src/refract/updater.py`
- Modify: `server/tests/test_updater.py`
- Modify: `README.md`
- Modify: `server/README.md`
- Modify: `CHANGELOG.md`
- Modify: `AGENTS.md`
- Modify: `plugin/README.md` (the `refract update` text)
- Modify: `plugin/skills/setting-up-refract/SKILL.md` (install the binary, not a checkout)
- Modify: `.github/workflows/release.yml` (no expression in a run block)
- Modify: `scripts/bump_version.py`, `server/tests/test_bump_version.py` (the crate versions in `Cargo.lock`)
- Modify: `server-rs/crates/refract/src/runner/processes.rs` (kill of a worker group that is already gone, found on Linux)
- Modify: `server-rs/crates/refract/src/runtime.rs`, `server-rs/crates/refract/src/api/mcp/tools.rs` (the submit reply holds the job before it starts), `server/tests/test_smoke.py` (a fast server must not beat the start timeout)
- Modify: `server/tests/test_upgrade_home.py` (wait for the repository facts that both servers fill in the background)
**Interfaces:**
- Uses: release asset names from Phase 18; release job from Phase 19
**Tasks:**
1. Write `install.sh` and `install.ps1` that download the asset for the platform, check its SHA-256, and put `refract` on `PATH`.
2. Change the Python `updater.py` to run the install script for the Rust binary and then `uv tool uninstall refract`, with tests. Document the two-step move for users on older versions.
3. Update the install sections of `README.md` and `server/README.md`, add a `## Unreleased` bullet to `CHANGELOG.md`, and describe `server-rs/` as the shipped server in `AGENTS.md`.
**Acceptance Criteria:**
- On this machine, `scripts/install.ps1` against a local fake release installs a working `refract`, and `refract --version` prints the version.
- `cd server && uv run pytest tests/test_updater.py -q` passes.
- `bash plugin/tests/run.sh` passes.
**Reviewer Checklist:**
- The Python updater never removes the uv install before the Rust binary runs.
- Docs keep line 1 of `README.md` as `# Refract <version>` and the `Version <version> ·` line in `server/README.md`.
**Worker Checks:**
- `cd server && uv run pytest tests/test_updater.py -q`
- `bash plugin/tests/run.sh`
**Verification Checks:**
- `cd server && uv run pytest -n auto -q`
- `bash plugin/tests/run.sh`
- `cd server/web && pnpm run typecheck && pnpm exec biome ci . && pnpm run check:bundle && pnpm run e2e`
