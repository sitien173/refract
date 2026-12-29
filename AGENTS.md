# AGENTS.md

Refract is a monorepo with these parts:

- `plugin/`: host plugin for Claude Code. Skills, slash commands, and hooks.
- `server-rs/`: the shipped server, a Cargo workspace with the crates `refract` (lib and `refract` binary) and `refract-agent-cli` (worker CLI drivers). Daemon, CLI, MCP tools, job scheduling, and updater. `server-rs/spikes/` holds standalone throwaway projects outside the workspace.
- `server/`: the black-box and repository tests (Python 3.12, not released), the React dashboard in `server/web/`, and the server docs. `REFRACT_BIN` names the binary under test. When it is unset, the tests run the debug build in `server-rs/target/`.
- `scripts/`: install scripts, release packaging, and the version script.

[`README.md`](README.md) covers usage. [`server/README.md`](server/README.md) covers configuration and the MCP tools. [`CONTRIBUTING.md`](CONTRIBUTING.md) covers code style; read it before writing code.

## Commands

```bash
# Test gates: run from the repository root
bash scripts/run_test_gates.sh fast     # after every edit, about 30 s
bash scripts/run_test_gates.sh python   # or rust, web, plugin: the part you changed
bash scripts/run_test_gates.sh broad    # before a push, about 11 min

# Black-box and repository tests: run from server/, after cargo build
cargo build --manifest-path ../server-rs/Cargo.toml
uv sync --all-extras
uv run pytest -n auto -q
uv run ruff check tests

# Plugin contract tests: run from the repository root
plugin/tests/run.sh

# Rust server: run from the repository root; rust-toolchain.toml pins the toolchain
cargo fmt --manifest-path server-rs/Cargo.toml --check
cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path server-rs/Cargo.toml

# Dashboard: run from server/web/
pnpm install
pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle
pnpm run e2e
```

CI runs the black-box tests and the Rust checks of `.github/workflows/server-rs.yml` on Linux, Windows, and macOS. Keep every change portable across all three.

## Invariants

- **Versions.** The version lives in many files, listed in `scripts/bump_version.py`, including the `[package]` version of each `server-rs/crates/*/Cargo.toml`. Change it only through that script. Line 1 of `README.md` is `# Refract <version>`, and `server/README.md` has a `Version <version> ·` line; keep both lines intact.
- **Changelog.** Add each user-visible change as a bullet under `## Unreleased` in `CHANGELOG.md`.
- **Dashboard bundle.** The built dashboard in `server-rs/crates/refract/dashboard` is committed. After editing `server/web/src`, run `pnpm run build` and commit the new bundle; `check:bundle` fails when it is stale.
- **Pinned docs.** `plugin/tests/test-contracts.sh` asserts exact phrases in `server/README.md`, `server/CLI_ARGUMENTS.md`, the plugin skills, and `plugin/skills/coordinating-work/references/tool-contract.md`. Read its assertions before editing those files.
- **Manifests.** The plugin description must match across `plugin/.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json`.
- **Example config.** `server/config.v4.toml` must load and use every supported key. Adding a config key means adding it there. Values stay placeholders such as `replace-me` or `example`.
- **Project checkout writes.** Refract writes into the project checkout only on a checkpoint restore that the Coordinator requests. A user edits `<repo>/.refract/config.toml` by hand.
- **Credentials.** Target settings other than `env` are copied into job records. Credentials go in `env` or the CLI's own login, never in `args` or a prompt.

## Test suite policy

- **Production authority.** The Rust binary `refract` (`server-rs/crates/refract` and `server-rs/crates/refract-agent-cli`) and the plugin hooks are the only production path that tests may certify. The Python server is removed, and `server-rs/spikes/` is throwaway code. Write no tests for either one, and never change production to match them.
- **Default check.** Run the `fast` gate after every edit, the gate of the part you changed next, and the `broad` gate only before a push or when asked. No gate has a known failure. The gates and their times are in `server/README.md`.
- **Fast gate.** Its test list in `scripts/run_test_gates.sh` is explicit. Add a test only when it needs no network, no credential, and no worker CLI, and runs in seconds.
- **Paid calls.** A test that calls a real worker CLI carries the `live` marker, or `#[ignore = "live: ..."]` in Rust, and stays outside every gate. Never pass `-m live`, `--ignored`, or `--include-ignored` unless the user asks. An offline test that reaches a real CLI is a defect.
- **Daemon tests.** A module that runs no worker uses `workerless_daemon` or `ContractDaemon(tmp_path, workers=False)`. Tests that share an expensive module fixture carry one `xdist_group` mark.
- **Stored data.** Tests of old database versions prove that user data still opens. Keep them.
- **Removal.** Do not hide a broken test with a skip or an xfail. Correct it from the source, or delete it after a production-path test holds its invariant. Search the docs for its title first.

## Server conventions

- Backend execution lives in the `refract-agent-cli` crate. The `refract` crate adapts it in `server-rs/crates/refract/src/runner/drivers.rs`. Workers launch as argv lists, never through a shell string.
- Tests that need a worker CLI use the fake CLIs in `server/tests/`, launched through `server/tests/launchers.py` so they run on Windows.
- Tests marked `live` call real worker CLIs and models. Run them only when the user asks.

## Plugin conventions

- Claude Code uses `refract:<skill>` and `mcp__plugin_refract_refract__<tool>`.
- Shared worker templates live in `plugin/shared/` and carry a `refract-shared-version` marker that the version script updates.

## Dashboard conventions

The dashboard uses pnpm, TypeScript, Vite, Tailwind CSS v4, shadcn/ui on Base UI, Zod, TanStack Query, Vitest, Playwright, and Biome. Follow the patterns already in `server/web/src`.
