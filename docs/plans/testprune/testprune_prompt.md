# Test prune prompt for Refract

Measured on 2026-12-29 at commit `7a97b19` (5.0.11), on Windows 11 with 8 logical processors. Paths are relative to the repository root. If HEAD moved, check each line number before you edit.

## 1. Role and mission

You are a senior test-infrastructure engineer. Make the Refract test suite tell the truth about the Rust server quickly: remove the few tests that prove nothing, cut the setup waits, and add a fast gate. The suite is green and almost all of it is production coverage, so this is a small, precise change and not a mass deletion.

If the `testprune` skill is installed, use it in `direct` mode with this file as the plan.

## 2. Production authority

The one production path is the Rust binary `refract`:

- `server-rs/crates/refract/src/main.rs` calls `refract::cli::main`. The crate `server-rs/crates/refract-agent-cli` runs the worker CLIs.
- `scripts/package_release.sh` builds it, and `.github/workflows/release.yml` ships it.
- `plugin/.mcp.json` and `plugin/hooks/hooks.json` connect Claude Code to it. The Python hook scripts in `plugin/hooks/` are production code.

Not production:

- The Python server. It is removed (`CHANGELOG.md:50`, `server/README.md:57`) and no source of it is in the tree.
- `server-rs/spikes/rmcp-tasks`. `server-rs/Cargo.toml:4` excludes it from the workspace, and no workflow names it. It has no test in a gate.

Never change production to match either one.

Names mislead here. `server/` holds tests and the dashboard, not a server. A Rust test with `python` in its name asserts current Rust behavior. "v1" to "v13" in `store/schema*.rs` are stored database versions, and those migration tests protect user data. Keep them all.

## 3. Effective defaults that tests assume

| Value | Default | Source |
|---|---|---|
| Binary under test | `server-rs/target/debug/refract`, or `REFRACT_BIN` | `server/tests/harness.py:17` |
| Port | 8765 | `server-rs/crates/refract/src/config/models.rs:16` |
| Config `schema_version` | 4 only | `config/models.rs:1198-1201` |
| Database schema | 13 | `server/tests/harness.py:21` |
| `max_jobs` | 4 | `config/models.rs:247` |
| `ask_timeout_s`, session ask, host job lease | 300, 600, 3600 | `config/models.rs:17-19` |
| Retry attempts, breaker threshold | 0, 3 | `config/models.rs:514`, `:260` |
| Backends | claude, agy, codex, pi | `server/tests/contract/conftest.py:291` |

## 4. Current state

The runner sees 110 test modules, and all are tracked: 44 Python, 54 Vitest, 9 Playwright, and 3 plugin TypeScript. There are also 3 plugin shell scripts and the Rust `#[cfg(test)]` modules. No test file is dirty, untracked, or ignored.

The skill's `scripts/test_inventory.py` reports "tracked in git: 0" on Windows, because it compares backslash paths with the forward-slash paths of Git. Use `git ls-files` there.

| Suite | Result | Wall time (s) |
|---|---|---|
| `cargo test` (after build) | 1809 passed, 4 ignored | 126.2 |
| `uv run pytest -n auto -q -rs` | 720 passed, 1 skipped, 3 deselected | 610.9 |
| `pnpm exec vitest run` | 733 passed | 128.3 |
| `playwright test` | 56 passed | 151.0 |
| `claude plugin test plugin` | 78 passed | 6.6 |
| `test-session-start.sh`, `test-host-job.sh`, `test-contracts.sh` | passed | 48.7, 20.3, 28.5 |

Known failures: 0. The one skip is `server/tests/test_install_scripts.py:119`, because the Windows script writes the user registry.

Hazards:

- Live tests call paid models: `server/tests/test_live_plugin_skills.py` (3 cases, marker `live`) and four `#[ignore = "live: calls paid models"]` tests at `server-rs/crates/refract/src/runner/drivers.rs:3415`, `:3453`, `:3520`, `:3587`. Never pass `-m live`, `--ignored`, or `--include-ignored`.
- `ContractDaemon.env()` puts the fake launchers before the inherited PATH (`server/tests/contract/conftest.py:323`). If a launcher is missing, the daemon can find the real, logged-in CLI of the developer.
- `server/tests/conftest.py` isolates `REFRACT_HOME` and sets `NO_NETWORK_ENV`. Keep both fixtures. No code loads a `.env` file.
- `server/web/playwright.config.ts` reuses a server on port 18765 outside CI. Set `E2E_PORT` to a free port.

## 5. Required work, in priority order

1. **Vacuous test.** `crosscheck_database_for_the_python_read_back` (`server-rs/crates/refract/src/store/database.rs:2366` to the end of the function) returns at once unless `REFRACT_RS_CROSSCHECK` is set, and then writes rows for a Python reader that no longer exists. Delete it and any test helper that only it uses. The round-trip tests of `store/` keep the invariant.
2. **Test that checks its own literal.** `the_output_structs_accept_a_rendered_payload` (`api/mcp/structured.rs`) parses a handwritten string into `ListOutput` and `WaitOutput`, which have `#[allow(dead_code)]` and no other user. The module comment says that it checks rendered payloads. It does not. The invariant is: the `structuredContent` of `list` and `wait` has every `required` field of the `outputSchema`. Confirm needed: whether `server/tests/test_mcp_schema_contract.py:84` and `:279` already prove it. If not, add one assertion there first. Then delete the test and both structs, and correct the comment.
3. **Silent passes.** `require_python!` (`runner/mod.rs:5-15`, 39 call sites) and `a_timeout_kills_a_child_of_pwsh` (`refract-agent-cli/src/transport.rs:1408`) return, and so pass, when an interpreter is missing. Make both panic when `CI` is set. Keep the local skip.
4. **Repeated golden replay.** The module fixture `replay` (`server/tests/golden/test_golden.py:237`) runs the whole scenario once in each xdist worker that gets a golden test. At least 5 replays of 42 to 50 s ran in the baseline. One worker alone needs 35.6 s for the fixture. Mark the tests that use `replay` with one `xdist_group` and add `--dist loadgroup` to `addopts` in `server/pyproject.toml`. Do not change the CI command: `test_release_workflows.py` pins it. Prove that `-n 0` and `-n auto` both work.
5. **Daemon startup on Windows.** Each `ContractDaemon` start probes four fake CLIs through PowerShell. Measured alone: 4.77 to 5.28 s with four launchers, 2.19 s with one, 0.53 s with none. Under `-n auto` many tests spend 16 s or more on it. Add an opt-in to `ContractDaemon` that, on Windows only, installs no launcher and sets a PATH of `bin_dir`, Git, and the system directories, so that no real CLI can be found. Use it only in modules that run no worker. Start with `api/test_http_auth.py`, `api/test_http_boards.py`, `api/test_http_csrf_drain.py`, `contract/test_security.py`, and `contract/test_board_tools.py`. In `contract/test_host_jobs.py`, exclude each test that calls `submit`. The default stays four launchers. If a test then fails because a backend is unavailable, put it back; do not change its assertion.
6. **Misplaced duplicates.** `test_e2e_serve_seeded_disables_quota_probes_before_starting_daemon` and `test_e2e_serve_seeded_disables_update_checks_before_starting_daemon` (`server/tests/test_dashboard_api.py:834-901`) differ only in the variable that they check. Merge them into one test in `server/tests/e2e/test_serve_seeded.py`. Keep the three assertions.
7. **Stale words.** `server/tests/contract/test_config.py:1` and `:10` say "pydantic". Name the `config_invalid` contract instead.

Do not touch `test_server_rs_runs_the_checks_of_the_removed_python_workflow` (`server/tests/test_release_workflows.py`). Its name looks stale, but it pins the live CI commands.

## 6. Removal standard

- Remove a tracked test with a targeted edit or `git rm`. The recovery commit is `7a97b19`.
- There are no untracked tests, so create no archive directory unless you find one.
- Live tests stay marked and outside every gate.
- Move an invariant to a production-path test before you delete its old test.
- Correct an expectation only with conclusive source authority. Otherwise leave it and list it.
- Before you delete or rename a test, search `docs/`, `plugin/tests/test-contracts.sh`, and the READMEs for its title.

## 7. Gates

Add `scripts/run_test_gates.sh` from the skill's `references/gate_script_template.sh`. It must run in Git Bash, Linux, and macOS Bash 3.2.

| Gate | Contents | Measured now (s) |
|---|---|---|
| `fast` | Rust `-p refract --lib -- config:: api::mcp:: store::` (534 tests) | 17.6 |
| | `tests/test_bump_version.py tests/test_release_workflows.py tests/test_cli_reports.py tests/contract/test_config.py` (81 tests, `-n 4`) | 13.4 |
| | `claude plugin test plugin` (78 tests), only if `claude` is on PATH | 6.6 |
| `rust` | all of `cargo test` | 126.2 |
| `python` | `uv run pytest -n auto -q -rs` | 610.9 |
| `web` | typecheck, Biome, Vitest, `check:bundle` | 181.4 |
| `plugin` | `plugin/tests/run.sh` | about 104 |
| `broad` | `rust`, `python`, `web`, `plugin` | sum of the above |

The times exclude the first build. The fast gate builds the debug binary before the Python tests. Live tests are documented only. No default test command changes its meaning, so CI and release scripts stay as they are.

## 8. Safety rules

Use the interpreter or toolchain first on PATH. Do not install or upgrade dependencies unless essential and justified. Make no paid, networked, or credentialed external call; keep every validation offline. Never run `git restore`, `git checkout --`, `git reset --hard`, or `git stash`. Preserve every pre-existing tracked and untracked change. Do not edit files dirty from other work; report them. Do not commit unless explicitly asked. Use targeted patches, not whole-file rewrites. Do not modify frozen historical artifacts. Do not delete the deprecated implementation itself.

Also: the version, changelog, and pinned-doc rules of `AGENTS.md` apply. Read the assertions of `plugin/tests/test-contracts.sh` before you edit `server/README.md`.

## 9. Execution model

- Time budget: two hours. Follow the order of section 5, then build the gates, then the docs.
- You may start at most two subagents. One can take the Rust items (1, 2, 3). One can take the Python items (4, 5, 6, 7). Two agents never edit the same file. Give them this file and the rule on paid calls. Read each diff before you trust the report.
- Verification loop: run the file you touched, then the fast gate. Run one subsystem gate after related items land. Run the broad gate once at the end. After Rust edits, also run the `cargo fmt` and `cargo clippy` commands of `AGENTS.md` once, because CI fails without them.
- Do not repeat this audit. Do not repeat the broad gate.

## 10. Deliverables

- `scripts/run_test_gates.sh`.
- The test edits of section 5.
- Docs: the gate commands and measured times in `server/README.md` (Development) and `README.md`. Both now say `uv run pytest` without `-n auto`, unlike `AGENTS.md:18`. Add the policy block of the skill's `references/agent_instruction_block.md` to `AGENTS.md`. There is no `CLAUDE.md`; do not create one.
- `docs/plans/testprune/LEDGER.md`: each change with its reason, the recovery hash, and the numbers before and after.
- No `CHANGELOG.md` bullet, because no change is visible to users.

## 11. Final report

Give the outcome first. Then use three labeled lists: Done, Optional, Parked. Give measured times before and after, the files changed, and what is left with the reason. If the skill is installed, use the format of its `references/final_report.md`, with both visualizations.

## 12. Stop rule

Stop at the time budget and report. A partial result with true numbers is better than a complete result that nobody measured. High-risk items are in `docs/plans/testprune/testprune_followups_prompt.md`. Do not start them.
