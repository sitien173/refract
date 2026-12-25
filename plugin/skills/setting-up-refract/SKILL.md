---
name: setting-up-refract
description: "Use when the user asks to install or set up Refract, its daemon, its worker CLIs, or its config.toml targets and profiles."
disable-model-invocation: true
---

# Setting Up Refract

## Role

This skill owns first-time Refract setup: daemon install, backend scan, and
the global `config.toml`. Backend names, detection commands, and field rules
live in [`../../setup/backends.md`](../../setup/backends.md); read it before
step 2. `coordinating-work` owns everything after the daemon
answers.

## Constraints

- Config lives at `$REFRACT_HOME/config.toml`, default `~/.refract/config.toml`.
- Ask one question per message with two to four bounded choices.
- Write only targets for backends the scan found.
- Back up an existing config to `config.toml.bak-<YYYYMMDD>` before any write,
  and show the full new file for approval first.
- Keep credentials in each CLI's own login or in the target `env` table.

## Workflow

Each step ends on its stated completion criterion.

1. **State.** Check for an existing config, an installed `refract`, and a
   reachable daemon: the `refract` MCP server's `list(path)` on the current Git root responds. Done when each is
   recorded as present or absent. With an existing config, ask: extend it,
   replace it, or stop.
2. **Scan.** Run every detect command in `backends.md`, then `--version` on
   each hit. Done when every backend is marked found or missing, with version.
   Zero found: list the four CLIs, stop, and ask the user to install one.
3. **Models.** For each found backend, run its listing command. Done when the
   user has picked the models to use per backend.
4. **Targets.** Propose one target per role the user wants: code, review,
   consult. Name ids `<backend>-<model>-<reasoning>-<role>`. Default review
   targets to the isolation and read-only `args` in `backends.md` where
   supported. Done
   when the user confirms the target list.
5. **Profiles.** Propose `[profiles.base]` mapping the agents `worker`,
   `review`, and `advise`. Review uses a target other than the implement
   target when one exists, so review stays independent. Offer extra profiles
   that `extends = "base"` and override one agent. Add `general` or a user
   agent only on request. Set
   `[daemon].default_profile = "base"`. Done when the user confirms.
6. **Write.** Assemble `[daemon]`, `[[targets]]`, and `[profiles.*]`. Keep
   daemon defaults unless the user asked otherwise. Done when the approved
   file is on disk.
7. **Install.** Skip when `refract --version` succeeds. Otherwise ask before
   running the install script. On Linux and macOS:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.sh | sh
   ```

   On Windows, in PowerShell:

   ```powershell
   irm https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.ps1 | iex
   ```

   Done when `refract --version` succeeds. The script puts the binary in
   `~/.refract/bin`; use that path until a new terminal has it on `PATH`.
8. **Verify.** Run `refract doctor`. Done when it exits 0:
   home writable and every target executable resolved. On failure, fix the
   named target or path and rerun.
9. **Serve.** Ask before starting `refract serve` as a background
   process. For a non-default host or port, the user sets `refract_url` in
   `/plugin configure refract@refract` and restarts the client. Done when
   `list(path)` on the current Git
   root succeeds and lists the configured profiles.

## Edge Cases

- **Per-project override.** The user wants different routing for one
  repository: write `.refract/config.toml` there with `[profiles.*]` and pass
  that `profile` on `submit`. Project `[[targets]]` entries may only merge
  `env` into existing global targets, named by `id`.
- **Doctor config error.** `refract doctor` prints `Configuration error:`:
  fix the named key and rerun step 8.
- **Daemon already running.** It reloads targets and profiles on the next
  tool call after the file changes; skip step 9 and confirm with
  `list(path)`. A `[daemon]` host or port change needs a restart: ask first,
  since active jobs would be interrupted.
