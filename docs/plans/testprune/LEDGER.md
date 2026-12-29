# Test prune ledger

Date: 2026-12-29. Start commit and recovery hash: `7a97b19` (5.0.11). Plan: `testprune_prompt.md`.

To recover a removed test, run `git show 7a97b19:<path>`.

## Changes

| Item | Change | Reason and authority |
|---|---|---|
| 1 | Deleted `crosscheck_database_for_the_python_read_back` (`store/database.rs`) and its unused import | It returned at once unless `REFRACT_RS_CROSSCHECK` was set, and its Python reader is removed. The other tests of `store/` hold the round trips. |
| 2 | Deleted `the_output_structs_accept_a_rendered_payload`, `ListOutput`, and `WaitOutput` (`api/mcp/structured.rs`), and corrected the module comment | The test parsed its own literal. `server/tests/test_mcp_schema_contract.py` already holds the invariant, so it got no new assertion: the MCP client session validates each `structuredContent` against the served `outputSchema` (`mcp/client/session.py:1118`), `_call` compares it with the text payload, and the keys of `list` and `wait` are compared as exact sets that equal the `required` lists. |
| 3 | `require_python!` (`runner/mod.rs`) and `a_timeout_kills_a_child_of_pwsh` (`transport.rs`) fail when `CI` is set and the interpreter is missing | They passed without a check. The local skip stays, and the pwsh skip now prints a message. |
| 4 | `xdist_group("golden_replay")` on the two golden tests that use `replay`, and `--dist loadgroup` in `server/pyproject.toml` | Each worker that got a golden test ran the whole replay. The CI command is unchanged. |
| 5 | `ContractDaemon(workers=False)` and the fixture `workerless_daemon`, used by five modules and by `contract/test_host_jobs.py` except its six tests that call `submit` | On Windows each fake CLI starts through PowerShell at each daemon start. The PATH then holds only `bin_dir`, Git, and the system directories. If a worker CLI is on that PATH, the daemon gets the four launchers as before. |
| 6 | Merged the two `serve_seeded` tests of `test_dashboard_api.py` into `e2e/test_serve_seeded.py::test_serve_seeded_starts_the_server_without_quota_probes_and_update_checks` | They differed only in the variable. The three assertions stay. |
| 7 | `contract/test_config.py` names the `config_invalid` contract, not pydantic | The server is Rust. |
| Extra | `Events.close()` in `contract/test_host_jobs.py` shuts down its socket first | Not in the plan. `close()` waited for the read thread, which waited for the 15 s keepalive frame of the server. No assertion changed. |
| Gates | Added `scripts/run_test_gates.sh` | `fast`, `rust`, `python`, `web`, `plugin`, `broad`. |
| Docs | `README.md`, `server/README.md`, `AGENTS.md` | Gate commands, times, and the test policy. |

No document or contract script outside this directory named a removed test.

## Numbers

All times are wall time in seconds on the same Windows 11 machine with 8 logical processors.

| Measurement | Plan baseline | `7a97b19` measured again | After |
|---|---|---|---|
| `uv run pytest -n auto` | 610.9 | 497.4 | 387.3 |
| Python results | 720 passed, 1 skipped | 720 passed, 1 skipped | 719 passed, 1 skipped |
| Golden replays in one run | at least 5 | at least 6 | 1 |
| Daemon start alone, four launchers | 4.77 to 5.28 | 2.14 to 2.22 | not changed |
| Daemon start alone, `workers=False` | 0.53 | none | 0.52 to 0.53 |
| `cargo test` | 126.2, 1809 passed, 4 ignored | not measured | 100, 1807 passed, 4 ignored |
| `web` | 181.4 | not measured | 104 |
| `plugin` | about 104 | not measured | 71 |
| `fast` gate | none | none | 30 |
| `broad` gate | none | none | 664 |

The machine was faster in this run than in the plan baseline. Compare the Python time with the 497.4 s that was measured again, not with 610.9 s. No change here touched the `web` or `plugin` checks, so their lower times are not a result of this work. The 497.4 s run used the test files of `7a97b19` and the current debug binary, whose production behavior is the same.

Checks of single items:

- Golden tests alone: 141 passed with `-n 0` in 12.8 s, and 141 passed with `-n auto` in 17.9 s, with one replay each.
- With `PATH` limited to System32: the pwsh test passes without `CI` and fails with `CI=1`. With `server/.venv` also moved away for the check, tests that use `require_python!` fail with `CI=1` and give the reason.

## Remaining

- Known failures: 0. The one skip is `server/tests/test_install_scripts.py:119`, because the Windows script writes the user registry.
- Live tests: 3 pytest cases and 4 Rust tests. None ran.
- `pnpm run e2e` (Playwright) is outside the gates and did not run.
- The items of `testprune_followups_prompt.md` are not started.
