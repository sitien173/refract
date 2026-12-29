# Test prune follow-up prompt for Refract

**Rule: prove the current production boundary before changing tests; do not change production merely to make an alternate provider, dead helper, or historical row pass.**

Run the `testprune` skill in `followups` mode if it is installed. Do this after the work in `testprune_prompt.md`. The time budget is 45 minutes. Line numbers are from commit `7a97b19`; check them first.

Production is the Rust binary `refract` (`server-rs/crates/refract` and `server-rs/crates/refract-agent-cli`) and the plugin hooks. The Python server is removed (`CHANGELOG.md:50`).

For each item: rank the claimants, make the decision, add one production-path regression before the smallest fix, and then edit. If authority is not conclusive, write `Confirm needed` and make no runtime change.

## Item 1: CI does not run the host-job hook against the real daemon

Claimants:

- `plugin/tests/test-host-job.sh:9` says that the cases replay against the debug build, or a stub without one. Lines 279-281 choose, and line 395 prints that the stub run skips job records, roles, and phase rows.
- `.github/workflows/plugin.yml` runs `plugin/tests/run.sh` with no Rust build, so CI uses the stub. Its job limit is 5 minutes.
- `.github/workflows/server-rs.yml`, job `harness`, builds the release binary, sets `REFRACT_BIN`, and also starts on `plugin/**` changes. It does not run this script.
- `CONTRIBUTING.md` section 7 says that the plugin tests run only on Ubuntu.

Decision: whether the `harness` job runs `plugin/tests/test-host-job.sh` on `ubuntu-latest` with its `REFRACT_BIN`.

If conclusive: add that one step, and add an assertion for it to `test_server_rs_runs_the_checks_of_the_removed_python_workflow` in `server/tests/test_release_workflows.py`. The local run with a real binary must print `host-job tests passed (real daemon)`. It did in the baseline, in 20.3 s. Leave `plugin.yml` as it is.

If not: write "Confirm needed: CI covers the host-job hook only with a stub server." Make no workflow change.

## Item 2: Rust tests that name a removed Python server as their authority

Claimants:

- `rg "fn [a-z0-9_]*python[a-z0-9_]*" server-rs/crates --glob "*.rs"` finds 85 functions. Some are production helpers, such as `python_json_dumps` (`store/schema_support.rs:124`) and `python_int` (`api/http/routes.rs:42`). Do not treat those as tests.
- `config/load.rs:660-665` says that the `parity` table comes from the Python loader. `KNOWN_DEVIATIONS` (about `:942`) records 8 cases where Rust differs, and `rust_loader_matches_the_python_loader_on_every_case` (`:985`) fails on any new difference.
- The Python loader is gone, so nobody can produce a new expected value from it.

Decision: whether these expected values are now the frozen contract of the Rust server. The test results do not depend on the answer; the names, the comments, and the deviation list do.

If conclusive: in `mod parity` only, make the Rust outcome the expected value of the 8 cases, remove `KNOWN_DEVIATIONS`, and reword the comment and the test name. The case count must stay the same. Do not mass-rename the other tests. Give their count in the report and list them under Optional.

If not: write "Confirm needed: the parity table still names the Python loader as its authority." Change nothing.

## Item 3: Historical data against deprecated paths

No test drives a retired implementation. Confirm this with a per-test table that has the columns test, stored version, what it proves, and class. Include at least:

- `store/schema.rs:1424`, `:1465`, `:1529`
- `store/schema_v9.rs:697`, `:856`
- `store/schema_v11.rs:566`, `store/schema_v12.rs:536`, and the test in `store/schema_v13.rs`
- the schema tests in `server/tests/contract/test_transcript.py`
- `server/tests/e2e/test_serve_seeded.py`, which opens a schema 12 database

Expected outcome: all are historical compatibility, which is production coverage. Never delete a schema, a migration, a refusal path, or a test of one. `server/tests/e2e/schema12.sql` is a frozen artifact, and `store/schema_v13.rs:88` compiles it in.

## Item 4: Retention record for the spike

Do not delete `server-rs/spikes/rmcp-tasks` (6 tracked files). Write a retention record in the ledger with these parts:

- Callers and registrations: `server-rs/Cargo.toml:4` excludes it, `AGENTS.md` describes `server-rs/spikes/`, and no workflow names it. Search again to confirm.
- Shared parts that must stay: the compatibility layer in `api/mcp/app.rs` (about `:423`) is production code, not part of the spike.
- Removal prerequisites: the owner agrees, and the findings in `FINDINGS.md` are kept or are no longer needed. Its `probe.py --target python` option has no target now.

Put the removal in a separate production-removal plan, not in this change.

## Item 5: Harness helpers inside the performance tool

Claimants: `server/tests/contract/conftest.py:29` and `contract/test_harness.py:18` import `descendants` and `process_table` from `server/tests/perf/measure.py`, a manual tool that pytest does not collect. `docs/plans/post-rust-hardening/PLAN.md:198` and its `DESIGN.md:118` cite lines of that file as the reference.

Decision: whether to move both helpers to `server/tests/harness.py` and import them in `measure.py`. Every daemon test on Windows uses them to stop processes, so the risk is wide and the gain is only clarity.

If you do it, move the code with no change in behavior and run `contract/test_harness.py` first. If time is short, write "Parked: works as is" and stop.

## Release-pipeline pin

Prove, and record in the ledger, that these still hold:

- `.github/workflows/release.yml` needs `plugin-tests` and `rust-tests`, which call `plugin.yml` and `server-rs.yml`.
- `server-rs.yml` runs all of `cargo test` (`:50`), `pnpm exec vitest run` (`:88`), and `uv run pytest -n auto -q -rs` (`:135`) on their platforms.
- `.github/workflows/bump.yml:67` runs `plugin/tests/run.sh`.

Then run `uv run pytest -n 0 -q tests/test_release_workflows.py` from `server/`. It has 20 tests. If a default test command changed its meaning, update the expected commands in that file in the same change.

## Safety rules

Use the interpreter or toolchain first on PATH. Do not install or upgrade dependencies unless essential and justified. Make no paid, networked, or credentialed external call; keep every validation offline. Never run `git restore`, `git checkout --`, `git reset --hard`, or `git stash`. Preserve every pre-existing tracked and untracked change. Do not edit files dirty from other work; report them. Do not commit unless explicitly asked. Use targeted patches, not whole-file rewrites. Do not modify frozen historical artifacts. Do not delete the deprecated implementation itself.

Never pass `-m live`, `--ignored`, or `--include-ignored`. Those tests call paid models. Do not push, and do not start a workflow.

## Execution

You may start one or two subagents for independent items. Items 1 and 2 are independent. Give each the decision, not the question, and keep adjudication yourself. Two agents never edit the same file. Run the file you touched, then `scripts/run_test_gates.sh fast`. Run one subsystem gate for each item that changed code. Do not repeat the broad gate more than once.

## Report

Use the "Follow-up run variant" of the skill's `references/final_report.md`. List each item with its decision, the evidence as `file:line`, and the words `Confirm needed` where they apply. Stop at 45 minutes and report.
