# AGENTS.md

Refract is a monorepo with these parts:

- `plugin/`: host plugin for Claude Code. Skills, slash commands, and hooks.
- `server-rs/`: the shipped server, a Cargo workspace with the crates `refract` (lib and `refract` binary) and `refract-agent-cli` (worker CLI drivers). Daemon, CLI, MCP tools, job scheduling, and updater. `server-rs/spikes/` holds standalone throwaway projects outside the workspace.
- `server/`: the Python 3.12 server that `server-rs/` replaces. It stays installable for one release, and a later change removes it. It also holds the React dashboard in `server/web/` and the black-box tests that run against both servers: `REFRACT_BIN` names the binary under test.
- `scripts/`: install scripts, release packaging, and the version script.

[`README.md`](README.md) covers usage. [`server/README.md`](server/README.md) covers configuration and the MCP tools. [`CONTRIBUTING.md`](CONTRIBUTING.md) covers code style; read it before writing code.

## Commands

```bash
# Python server: run from server/
uv sync --all-extras
uv run pytest -n auto -q

# Black-box tests against the Rust server: run from server/
REFRACT_BIN="$PWD/../server-rs/target/debug/refract" uv run pytest tests/contract tests/e2e tests/golden tests/api -n auto -q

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

CI runs the server tests, and the Rust checks of `.github/workflows/server-rs.yml`, on Linux, Windows, and macOS. Keep every change portable across all three.

## Invariants

- **Versions.** The version lives in many files, listed in `scripts/bump_version.py`, including the `[package]` version of each `server-rs/crates/*/Cargo.toml`. Change it only through that script. Line 1 of `README.md` is `# Refract <version>`, and `server/README.md` has a `Version <version> ·` line; keep both lines intact.
- **Changelog.** Add each user-visible change as a bullet under `## Unreleased` in `CHANGELOG.md`.
- **Dashboard bundle.** The built dashboard in `server/src/refract/dashboard_static/app` is committed. After editing `server/web/src`, run `pnpm run build` and commit the new bundle; `check:bundle` fails when it is stale.
- **Pinned docs.** `plugin/tests/test-contracts.sh` asserts exact phrases in `server/README.md`, `server/CLI_ARGUMENTS.md`, the plugin skills, and `plugin/skills/coordinating-work/references/tool-contract.md`. Read its assertions before editing those files.
- **Manifests.** The plugin description must match across `plugin/.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json`.
- **Example config.** `server/config.v4.toml` must load and use every supported key. Adding a config key means adding it there. Values stay placeholders such as `replace-me` or `example`.
- **Project checkout writes.** Refract writes into the project checkout only on a checkpoint restore that the Coordinator requests. A user edits `<repo>/.refract/config.toml` by hand.
- **Credentials.** Target settings other than `env` are copied into job records. Credentials go in `env` or the CLI's own login, never in `args` or a prompt.

## Server conventions

- Backend execution lives in the `coding_agent_cli` library. `server/src/refract/runner/drivers.py` adapts it and adds the permission flags. Workers launch as argv lists with `shell=False`.
- Tests that need a worker CLI use the fake CLIs in `server/tests/`, launched through `server/tests/launchers.py` so they run on Windows.
- Tests marked `live` call real worker CLIs and models. Run them only when the user asks.

## Plugin conventions

- Claude Code uses `refract:<skill>` and `mcp__plugin_refract_refract__<tool>`.
- Shared worker templates live in `plugin/shared/` and carry a `refract-shared-version` marker that the version script updates.

## Dashboard conventions

The dashboard uses pnpm, TypeScript, Vite, Tailwind CSS v4, shadcn/ui on Base UI, Zod, TanStack Query, Vitest, Playwright, and Biome. Follow the patterns already in `server/web/src`.
