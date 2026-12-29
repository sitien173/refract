# Refract server

Version 5.0.11 · [Repository](https://github.com/sitien173/refract)

A local daemon that runs coding-agent CLIs as durable jobs. A Coordinator agent submits jobs over MCP. The daemon picks a target from a profile, runs the worker CLI in the project directory, and stores the session and result. Inside Git, the project is the repository root. Outside Git, it is the directory itself. A plan board in the daemon holds every plan record except `DESIGN.md` and `PLAN.md`.

Claude Code moves an MCP call in the main conversation that runs past 2 minutes to a background task. The Refract MCP server timeout is 3660 seconds.

## Install

On Linux and macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.ps1 | iex
```

The script downloads the `refract` binary of the latest release for the platform, compares its SHA-256 with the checksum file of the release, runs it once, and installs it in `~/.refract/bin`. It adds that directory to `PATH`, in the shell profile or in the user environment of Windows. The release has binaries for Windows on x86_64 and for Linux and macOS on x86_64 and arm64. The Linux binary needs glibc 2.35 or newer. The binary needs no Python.

| Variable | Effect on the install script |
| --- | --- |
| `REFRACT_VERSION` | Release to install, such as `5.1.0`. Default: the latest release |
| `REFRACT_INSTALL_DIR` | Directory of the binary. Default: `~/.refract/bin` |
| `REFRACT_NO_MODIFY_PATH` | Set to `1` to leave `PATH` unchanged |
| `REFRACT_DOWNLOAD_URL` | Base URL of the release assets, for a mirror. It needs `REFRACT_VERSION` |

From a clone:

```bash
cargo install --locked --path server-rs/crates/refract
```

### Move from the Python server

Releases up to 5.0.7 have only the Python server, which `uv tool install` installs. The Rust server uses the same home directory, configuration, and database. On its first start, it migrates the database to the current schema.

1. Get the last Python release, at the tag `v5.0.8`. Its `refract update` knows the Rust server:

   ```bash
   uv tool install --force "refract @ git+https://github.com/sitien173/refract@v5.0.8#subdirectory=server"
   ```

2. Stop the daemon and move:

   ```bash
   refract stop
   refract update
   ```

`refract update` runs the install script of the latest release and then the new binary. Only when the binary reports its version does it run `uv tool uninstall refract`. When a step fails, the Python server stays installed. On Windows, uv removes the Python server after the command ends. When the login service is installed, open a new terminal and run `refract service install`, so that the service starts the new binary.

Later releases have no Python server. The tag `v5.0.8` keeps it installable. After the move, update the plugin too, as [Upgrading from 5.x](#upgrading-from-5x) says.

## CLI

| Command | Purpose |
| --- | --- |
| `refract serve` | Run the daemon. Flags: `--host`, `--port`, `--log-level`, `--log-file`. |
| `refract doctor` | Check that the state directory is writable and every target executable resolves. |
| `refract status` | Report whether the configured daemon answers and its PID when available. Exit 0 when running, 1 otherwise. |
| `refract stop [--force]` | Stop the daemon when idle. `--force` interrupts running jobs and keeps queued jobs for the next start. |
| `refract restart [--force]` | Stop and start the daemon. `--force` interrupts running jobs; queued jobs remain queued for the restarted daemon. |
| `refract service install [--dry-run]` | Install a per-user service that starts the daemon at login, then start the daemon. `--dry-run` prints the service definition and the commands. See [Start at login](#start-at-login). |
| `refract service uninstall [--force] [--dry-run]` | Stop the daemon as `refract stop` does, then remove the service. |
| `refract service status` | Print the service manager, the definition location, and whether the service is installed. Exit 0 when installed, 1 otherwise. |
| `refract ask [--job ID] "<question>"` | Ask the Coordinator a question from inside a worker job. |
| `refract memory add\|supersede\|search\|show\|summary` | Keep user and project memory for later sessions. See [User memory](#user-memory). |
| `refract watch [--path DIR]` | Print current-project job endings, pending questions, and board posts that mention `role:coordinator` for the Claude Code monitor. Defaults to the current directory. |
| `refract board prompt [--job ID]` | Print the newest `prompt` post of the worker job's phase. Without `--job`, uses `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN`. |
| `refract board context [--job ID]` | Print the `decision` posts of the job's phase, the newest `result` post of each dependency phase, and the posts that mention the job, its phase, its agent role, or `all`. The first call prints all of them, and later calls print only newer posts, at most 50 for each call. |
| `refract board post --kind note\|message [--to TARGETS] [--job ID]` | Post the body from standard input. `--to` takes comma-separated mentions such as `phase:2,role:coordinator`. A body holds at most 64 KiB and must not contain the job token. |
| `refract update-steps [--job ID]` | Read `{"steps":[{"title":str,"status":str}]}` as UTF-8 JSON from standard input and post the worker job's live checklist to `/steps` using `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN`. Prints nothing and exits 0 on success; writes the error to standard error and exits 1 on failure. |
| `refract update [--check]` | Install the latest release of the server when it is newer, and print the update command of the Claude Code plugin. The server that runs keeps its old binary until `refract restart`. `--check` only updates the 24-hour cache and prints nothing. |
| `refract install -p claude [--scope S] [--dry-run] [--source SOURCE]` | Install the plugin through Claude Code. `-p` accepts `claude` or `all`. Scope is `user`, `project`, or `local`. `--dry-run` prints planned commands. `--source` selects a plugin path or URL. |
| `refract uninstall -p claude [--scope S] [--dry-run]` | Remove the Claude Code plugin with the same host, scope, and dry-run options. |
| `refract stats [--days N] [--json]` | Show local usage stats. `--days` is `1`, `7`, `30`, or `365`; the default is `7`. `--json` prints the API response unchanged. Needs a running daemon. |

`--job <id>` serves a host agent, whose shell has no `REFRACT_ASK_URL` or `REFRACT_ASK_TOKEN`. It makes the command read the host and port from `daemon.json` (loopback only) and the token from `<REFRACT_HOME>/host-tokens/<id>`. The command never prints the token, and each call renews the lease of the host job. See [Host job option](CLI_ARGUMENTS.md#host-job-option).

In interactive Claude Code sessions, the plugin monitor runs `refract watch`.
It reports job endings and pending questions for the current Git project. Plugin
monitors do not run with `-p`; use `wait` to read job details in either mode.

> [!WARNING]
> MCP authentication is off by default (`[daemon] mcp_auth = false`). Set `mcp_auth = true` to require a bearer token on `/mcp`. `refract serve` binds a host that is not loopback only when `[daemon] remote_access = true`; see [Remote access](#remote-access). Without it, `refract serve` refuses such a host and `/mcp` rejects a request with a non-loopback Host or Origin.

### Start at login

`refract service install` installs the daemon as a service of the current user. The service runs `refract serve` with the path of the installed `refract` binary.

| Platform | Service | Restart after a crash | Output |
| --- | --- | --- | --- |
| Linux | systemd user unit `~/.config/systemd/user/refract.service` (`$XDG_CONFIG_HOME` when set) | `Restart=on-failure` after 5 seconds, at most 3 starts in 60 seconds | `journalctl --user -u refract` |
| macOS | launchd agent `~/Library/LaunchAgents/dev.refract.daemon.plist` | `KeepAlive` with `SuccessfulExit = false`, at most once in 30 seconds | `~/.refract/service.log` |
| Windows | Value `Refract` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, which runs `refract.exe serve --background`. It starts `refract.exe serve` with a hidden console and exits | No | `~/.refract/service.log` |

- The systemd unit and the launchd agent keep `PATH` and `REFRACT_HOME` from the shell that runs `refract service install`, so the daemon finds the same worker CLIs. They get no other shell variable, such as `REFRACT_TELEGRAM_BOT_TOKEN`. Run `refract service install` again after a change to `PATH` or to the Refract install.
- On Windows, the daemon reads the user environment variables, not the install shell. Set `REFRACT_HOME` there with `setx` when you use it.
- On Windows, the daemon runs with a hidden console, also when `refract service install`, `refract restart`, or another command starts it in the background. The programs it starts, such as worker CLIs and `agy usage`, share that console and open no window.
- A systemd user unit starts at login. To start it at boot, run `loginctl enable-linger "$USER"`.
- `refract stop` exits with status 0, so no service manager starts the daemon again. `refract restart`, and `refract service install` when the daemon is stopped, start the daemon through the service manager. If the daemon already runs outside the service, `refract service install` leaves it running and asks for `refract restart`.
- `refract service uninstall` refuses to remove the service while jobs run, as `refract stop` does. `--force` interrupts them.

### User memory

`refract memory` keeps the preferences, decisions, constraints, and style rules
that a user states or selects. There are two tiers. The global tier applies in
every project. The project tier applies to one repository, and all its
worktrees share it.

| File | Content |
| --- | --- |
| `REFRACT_HOME/memory/global/memory.md` | Active global entries. |
| `REFRACT_HOME/memory/global/history.md` | Superseded global entries. |
| `REFRACT_HOME/memory/projects/<key>/memory.md` | Active entries of one repository. |
| `REFRACT_HOME/memory/projects/<key>/history.md` | Superseded entries of one repository. |

`REFRACT_HOME` defaults to `~/.refract`. Memory never enters the project
checkout. The files are plain Markdown, and you can edit them by hand. An entry
starts at a `## ` heading. Its optional fields take these values:

| Field | Allowed values |
| --- | --- |
| `Kind` | `preference`, `decision`, `constraint`, `style` |
| `Status` | `active`, `superseded` |
| `Confidence` | `stated`, `chosen`, `inferred` |

Field names and values match in any letter case. A section with another value
cannot be read. The same applies to a section with a `- Confidence: inferred` or
`- Status: superseded` line below its fields. The memory commands name such a
section in a warning and keep it as it is. A replacement of a pinned entry is
pinned too. To remove a pin, delete the `Pinned` line by hand.

The project key comes from the repository root, or from the folder outside Git,
so it stays the same after `git init`. A bare repository or a submodule keys on
its Git directory. When a repository moves, its key changes. The `root:` comment at the top of a project
file shows which repository it belonged to.

The dashboard shows both tiers, with the superseded entries, at
`/dashboard/memory`. That page reads the files and changes nothing. A remote user
who logs in to the dashboard can read them.

The plugin adds the summary of the titles to the start of a Claude Code session,
and the `/refract:remember` skill records entries. For the flags, the privacy
filter, and the worker limits, see
[User memory](CLI_ARGUMENTS.md#user-memory).

## Configuration

The daemon reads `~/.refract/config.toml`. Set `REFRACT_HOME` to use another state directory. [`config.v4.toml`](config.v4.toml) is a complete example covering every key.

The file must set `schema_version = 4` at the top level. A missing `schema_version` or an unknown key stops the daemon with `config_invalid`, a `loc`, and a fix hint.

The daemon reloads targets and profiles on the next tool call after the file changes. Changes to `[daemon]` `host`, `port`, `max_jobs`, `ask_timeout_s`, `mcp_auth`, or `remote_access` need a restart.

### `[daemon]`

| Key | Default | Meaning |
| --- | --- | --- |
| `default_profile` | required | Profile used when `submit` names none |
| `host` | `"127.0.0.1"` | Bind address. A host that is not loopback needs `remote_access = true` |
| `port` | `8765` | Bind port |
| `max_jobs` | `4` | Jobs running at once across all projects |
| `breaker_failure_threshold` | `3` | Consecutive failures before a target's circuit opens |
| `breaker_base_cooldown_s` | `60` | First cooldown for an open circuit |
| `breaker_max_cooldown_s` | `900` | Cooldown ceiling |
| `ask_timeout_s` | `300` | How long `refract ask` waits for an answer |
| `host_job_lease_s` | `3600` | Seconds a host job may run without a `refract` call from its host agent. Each call with the host token renews the lease. Past it, the job becomes `interrupted`, its token is revoked, and its open question expires |
| `session_ask_timeout_s` | `600` | Seconds a Claude Code tool question waits for an answer; from 30 to 3540 |
| `mcp_auth` | `false` | Require `Authorization: Bearer <token>` on `/mcp` using `~/.refract/mcp_token` |
| `remote_access` | `false` | Allow a `host` that is not loopback and serve clients that are not loopback after a login with `mcp_token`; see [Remote access](#remote-access) |
| `quota_threshold_percent` | `95` | Quota percent used, from 1 to 100, at which a provider's targets move to the end of a job's route order |
| `quota_poll_interval_s` | `300` | Seconds a provider quota reading stays cached, and the dashboard quota poll interval |
| `default_strategy` | `quota-first` | Route strategy for profile entries that omit `strategy`. Accepted values: `quota-first`, `round-robin`, `quota-balanced`, `weighted`, and `least-active`. |

### `[logging]` and `[notifications]`

`[logging]` accepts `level`, `file`, `max_bytes`, and `backup_count`. `file` defaults to `refract.log` under the state directory; set it to `false` to log to stderr. `[notifications].enabled = true` sends a desktop notification when a job finishes. While `refract serve` runs, the daemon also checks for a newer stable Refract release 15 seconds after start and every hour after that, throttled to at most one automatic release check per 24 hours, shared through `${REFRACT_HOME:-~/.refract}/update-check.json`. When `[notifications].enabled = true`, the daemon attempts one desktop notification for each newer version it detects with title `Refract update available` and message `Refract <version> is available. Run: refract update`. It records the claimed version in `${REFRACT_HOME:-~/.refract}/update-notified.json` before attempting delivery, so a daemon restart does not repeat the notice and the daemon does not retry a failed delivery; that file is not written when `[notifications].enabled = false`. Set `REFRACT_NO_UPDATE_CHECK` to `1`, `true`, or `yes` in any letter case to stop the daemon check, the dashboard banner, and the update desktop notification.

### `[checkpoint]`

The daemon stores plan checkpoints under `REFRACT_HOME/checkpoints/`. A checkpoint copies each included project file once by its SHA-256 hash.

| Key | Default | Meaning |
| --- | --- | --- |
| `max_bytes` | `1073741824` | Largest total file size of one capture. A larger capture fails with `checkpoint_too_large`. |
| `max_file_bytes` | `52428800` | Largest file whose content a capture stores. A larger file is hashed only and cannot be restored. |
| `exclude` | `[]` | Extra globs to leave out. A glob that ends in `/` names a directory. |
| `patch_exclude` | `[]` | Globs of paths that stay in the capture but leave their text out of a review patch. A glob that ends in `/` names a directory. An empty string or a NUL character fails validation. |

In a Git project, a capture includes the files that `git ls-files --cached --others --exclude-standard` lists. Outside Git, it walks the tree and skips `.git/`, `.hg/`, `.svn/`, `node_modules/`, `.venv/`, `venv/`, `__pycache__/`, `.pytest_cache/`, `.mypy_cache/`, `.ruff_cache/`, `.tox/`, `dist/`, `build/`, `target/`, `.next/`, `.turbo/`, and `.refract/`. A capture never includes `.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`, `*.p12`, `*.pfx`, `.npmrc`, `.pypirc`, or `.netrc`. A project's `.refract/config.toml` can add globs with `[checkpoint] exclude` and `[checkpoint] patch_exclude`; a project pattern adds to the daemon patterns.

A changed path that matches `patch_exclude` stays in `checkpoint op=diff` `changed` with `patch_excluded: true`. It keeps its claim attribution and counts for `unclaimed`, because the capture holds the file. The patch has one line for it, `Generated file a/<path> and b/<path> differ`, and the `note` gives the count. A pattern that matches a source file hides its text from the reviewer. A user adds the pattern by hand, for example for the committed dashboard bundle:

```toml
[checkpoint]
patch_exclude = ["server-rs/crates/refract/dashboard/"]
```

### `[telegram]`

Set `user_id` to a positive Telegram user ID to allow that user to answer session questions. The bot also needs `REFRACT_TELEGRAM_BOT_TOKEN` at daemon startup.

### `[[targets]]`

A target is one worker CLI with fixed settings. `id` and `backend` are required. `backend` is one of `codex`, `claude`, `pi`, or `agy`.

| Key | Meaning |
| --- | --- |
| `model` | Model passed to the CLI |
| `reasoning` | Default reasoning level, translated per backend (rewrites the model variant for `agy`) |
| `backend_profile` | Codex configuration profile |
| `system_prompt` | System prompt for `pi` and `claude` |
| `args` | Extra CLI options, one token per array item |
| `max_concurrency` | Jobs this target runs at once; default `1` |
| `retry` | `{ attempts, codes, patterns }`: retry a matching failure on the same target. A policy without `codes` or `patterns` retries nothing. |
| `env` | Environment variables for the worker process (rejects `REFRACT_ASK_*` and `REFRACT_TOKEN`) |

> [!IMPORTANT]
> Put credentials in each CLI's own login or in `env`. Every target setting except `env` is copied into job records.

A Claude target billed by API key or usage credits gets a 5-minute prompt cache. Set `CLAUDE_CODE_PROMPT_CACHE_TTL = "1h"` in its `env` to keep the cache for 1 hour at a higher cache-write price. This needs Claude Code v2.1.242 or later.

[`CLI_ARGUMENTS.md`](CLI_ARGUMENTS.md) lists the flags each backend accepts and which ones the `coding_agent_cli` library or Refract owns.

### Retry Codes

`retry.codes` matches the `error_code` of a retryable failure. The codes come from the `coding_agent_cli` library. The outcome column shows how Refract treats each code.

| Code | Outcome | Meaning |
| --- | --- | --- |
| `timeout` | Retryable | The run hit its time limit. |
| `service_error` | Retryable | The provider reported a service error. |
| `execution_error` | Retryable | The CLI failed without a more specific code, such as a nonzero exit. |
| `stdin_failed` | Retryable | Writing the prompt to the CLI standard input failed. |
| `no_output` | Retryable | The CLI produced no assistant text. |
| `context_overflow` | Retryable, never retried on the same target | The prompt exceeded the context window. |
| `bad_cwd` | Request fatal | The working directory is not a directory. |
| `invalid_prompt` | Request fatal | The prompt is not valid UTF-8 or contains a NUL byte. |
| `invalid_args` | Target fatal | `args` conflicts with a flag the driver owns. |
| `unsupported_option` | Target fatal | The backend does not support a target field. |
| `invalid_model` | Target fatal | The CLI rejected the model. |
| `missing_cli` | Target fatal | The CLI is not on `PATH`. |
| `spawn_failed` | Target fatal | The CLI could not start. |
| `auth` | Target fatal | The CLI is not logged in or the credential failed. |

A request fatal failure is not retried and does not count toward the circuit breaker. A target fatal failure is not retried and opens the target circuit at once.

An unknown `retry.codes` value fails config loading with `config_invalid` at the exact `loc`. A value removed in 3.0.4 names its replacement:

| Removed code | Replacement |
| --- | --- |
| `no_agent_messages` | `no_output` |
| `fatal_backend` | `auth`, `invalid_model`, or `service_error` |
| `bad_cd` | `bad_cwd` |
| `request_fatal` | `no_output` |

`retry.patterns` match the error text. The library changed some error messages, so re-check any pattern that matched the old text, for example `backend command exited with status` or `The <backend> CLI was not found on PATH`.

### `[profiles.*]`

A profile maps agent names to targets. See [Agents](#agents). A value can be one target id, an ordered list where later ids are fallbacks, or a table with `targets`, `timeout_s`, `reasoning`, `strategy`, and `weights`. `timeout_s` limits each attempt in seconds. Use `0` for no limit. `reasoning` sets a default reasoning override for that agent in this profile. `strategy` sets how the daemon orders the targets at job start.

```toml
[profiles.base]
worker = "codex-high-code"
review = ["pi-high-review", "claude-opus-code"]
advise = { targets = ["agy-gemini-consult"], timeout_s = 1800, reasoning = "high" }
general = { targets = ["codex-high-code", "claude-opus-code"], strategy = "round-robin" }

[profiles.claude_impl]
extends = "base"
worker = "claude-opus-code"
```

`extends` inherits one parent profile. An agent that no profile in the chain maps fails with `agent_unrouted`.

#### Route strategy

The daemon computes the route order once, when a job starts. Each routed job writes one `routing.order` log event. The event has `job_id`, `profile`, `agent`, `strategy`, `order`, and `moved`. Each `moved` entry has `target`, `provider`, and `used_percent`. The execution plan stores `selection.strategy`. A job attempts the targets in the routed order. Moving a target to the end records no attempt row.

An entry without `strategy` uses `[daemon]` `default_strategy`.
An explicit entry `strategy` overrides that default.
To set `weights`, the entry still needs `strategy = "weighted"`.
The project config has no `[daemon]` table, so project profiles use the global value.
An invalid `default_strategy` value fails the config load.

- `quota-first` is the default when `[daemon]` `default_strategy` is not set. It keeps the configured order and puts the sticky target first if it is in the list, even for a fresh job.
- `round-robin` rotates the configured order for each new job. The daemon keeps one in-memory counter per profile and route agent. The counter resets at daemon restart.
- `quota-balanced` ranks targets by cached quota usage. It uses the highest counted window for each provider and puts the lowest usage first. Targets with no usable reading follow. These include `pi` targets, targets with `env`, and targets with failed or stale reads. The quota gate puts gated targets last. Gated targets keep their usage order unless the sticky rule moves one ahead of the others. This strategy does not spread bursts. Jobs can prefer the same target until the quota cache refreshes.
- `weighted` uses one weighted random draw to pick the first target. The other targets keep the configured order. There is no draw with only one target. The strategy keeps no state.
- `least-active` uses a snapshot of running attempts at job start. It sorts targets by running attempts divided by `max_concurrency`, lowest first. Jobs that start together can prefer the same target.

Ties keep the configured order when sorting by quota usage or load. With any strategy except `quota-first`, the sticky target goes first only when `fresh=false` and the target is in the list. The rest keep their strategy order. When the sticky target goes first, the daemon does not advance the `round-robin` counter or make a weighted draw. The quota gate runs after every strategy. It moves the targets of gated providers to the end and keeps their relative order.

The optional `weights` table is keyed by target id. Each weight must be an integer of 1 or more. A target without a weight uses weight `1`. An invalid weight gives `invalid_weight`. A key not listed in `targets` gives `unknown_weight_target`. Setting `weights` with any strategy other than `weighted` gives `weights_strategy_mismatch`.

In [the example config](config.v4.toml), the `openai` profile uses `weighted` for `review` with `weights = { "codex/terra-high" = 3 }`.

The quota gate uses `[daemon]` `quota_threshold_percent`. A provider is gated when its reading has status `ok`, is not stale, and has a window with `used_percent` at or above `quota_threshold_percent`. A window whose `resets_at` is in the past does not count. The providers are `claude`, `codex`, and `antigravity` for `agy` targets. A `pi` target and a target with `env` are never gated. A failed, disabled, or stale reading gates nothing. At job start the daemon probes a provider only when its cached reading is older than `quota_poll_interval_s` seconds. When every target of the job is gateable and uses the same provider, the daemon does not probe, because a gate cannot change the order. A probe can delay a job start by up to 5 seconds, or 20 seconds for `agy`. `REFRACT_QUOTA_PROBE=0` turns the gate off.

A profile with an error does not stop the daemon. The loader reports each error as a profile issue and removes only the broken part:

- An invalid agent entry removes that one agent from the profile. A child profile inherits the issue unless the child maps the agent again. An invalid `reasoning` value outside the union of supported lowercase backend values produces issue code `invalid_reasoning` (`Profile agent has invalid reasoning`) without running any CLI.
- A profile that has a cycle, an unknown parent, an invalid `extends` value, or no content is removed. Each profile that extends it is removed too.
- `default_profile` loads if the profile is declared, even when the profile has an issue. An undeclared `default_profile` fails the load.
- `submit` for a removed profile or a removed entry returns `config_invalid`. `list` shows each issue under `profiles.issues`. `refract doctor` lists each issue under `profile_issues` and exits 1.
### Reasoning overrides

Reasoning levels follow three-level precedence for each route target: `submit(reasoning=...)`, else the profile agent entry `reasoning`, else `target.reasoning`. An empty string means no override. Refract stores the override (`submit` or profile entry) in the execution plan under `selection.reasoning` and records each attempt's effective level in `attempts.reasoning`.

Values must be exact lowercase strings; Refract does not trim whitespace or fold case:

| Backend | Valid `reasoning` values | CLI translation |
| --- | --- | --- |
| `claude` | `low`, `medium`, `high`, `xhigh`, `max` | `--effort <value>` |
| `codex` | `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`, `persistent` | `-c model_reasoning_effort="<value>"` (placed after target `args`) |
| `pi` | `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` | `--thinking <value>` |
| `agy` | `low`, `medium`, `high`, `xhigh` (must exist for the model in `agy models`) | `--model <variant>` (never `--effort`) |

- **Admission validation:** Before creating the job row, Refract validates a non-empty override against the backend of each route target (and for `agy`, validates the effective level `override or target.reasoning`). An unsupported value returns `invalid_request` naming the target, backend, and valid values. A `pi` target whose `model` ends in a `:<level>` suffix combined with a `submit` or profile override returns `invalid_request` because the two sources conflict.
- **Agy model rewrite and cache:** For an `agy` target with an effective reasoning level, Refract reads the model catalog via `agy models` (30 s timeout, cached in memory for 1 hour, read outside the admission lock) and rewrites `model` to the catalog variant for that level while keeping the target's name form (a base or level display name such as `Gemini 4 Carbon` or `Gemini 4 Argon (High)`, or a base or level id such as `gemini-4-carbon`). Refract stores the rewritten variants in the plan under `model_overrides`, passes them via `--model`, and never sends `--effort` to `agy`. An `agy` target with no effective level runs its configured model unchanged and does not read the catalog. A catalog read failure (missing `agy` on `PATH`, timeout after 30 s, nonzero exit, or no parsed entries) returns `targets_unavailable` with `retry_after_s = 60`. A model with no variant for the level returns `invalid_request` naming the target, model, and catalog levels. If an `agy` attempt fails with an error containing `invalid model selection`, Refract clears the catalog cache so the next admission refreshes it.

### Project overrides

A repository can add `.refract/config.toml` with its own `[profiles.*]`. Its `[[targets]]` entries may only add `env` to global targets, matched by `id`.

### Agents

An agent is a name that a profile maps to targets. `submit` takes the agent name and a prompt. Names use lowercase letters, digits, and hyphens. The Refract plugin uses `worker`, `review`, `advise`, and `general`. A profile can map any other name too. An agent that the profile does not map returns `agent_unrouted`. `list` returns each agent name that a profile maps.

The prompt carries all worker instructions. Refract adds one instruction of its own to the worker system prompt. It tells the worker how to report progress steps with `refract update-steps`. Refract adds it only when the worker gets the question channel `REFRACT_ASK_URL`. It uses this channel for each backend:

| Backend | Channel |
| --- | --- |
| `claude` | `--append-system-prompt-file` |
| `codex` | `-c developer_instructions=...` |
| `pi` | `--append-system-prompt` |
| `agy` | `--add-dir` with a folder that holds an `AGENTS.md` file |

The files for one attempt live in `<state>/runs/<job>/<seq>` and are removed when the attempt ends. An `agy` attempt instead uses `<state>/agy-sessions/<key>`, one folder for each worker session, and Refract keeps that folder, because a resumed Agy conversation runs commands in it. Refract writes nothing into a provider home such as `~/.claude` or `~/.codex`. A worker attempt writes nothing into the project checkout.

### Upgrading from 3.x

1. Set `schema_version = 4` in `~/.refract/config.toml` and in each `<repo>/.refract/config.toml`.
2. Rename the profile keys: `implement` to `worker`, `consult` to `advise`, and `other` to `general`. `review` keeps its name. A config with `schema_version = 1` fails with `config_invalid`.
3. Delete `~/.refract/task_guide.json` and any `<repo>/.refract/task_guide.json`. Refract 4 ignores these files.
4. Update the plugin and the server together. A 3.x plugin calls `submit` with `workflow`, and Refract 4 rejects that call with `invalid_request`.

On the first start, the daemon migrates `refract.db` from schema 1 to the current schema in place, backing up each step to `refract.db.<version>.bak`. Old jobs keep their history with the new agent names.

### Upgrading from 5.x

1. Finish or close each active board before the update. [The changelog](../CHANGELOG.md) lists the removed modes.
2. Update the server and the plugin together. The new plugin and the old server do not work together, and the reverse also fails. Run `refract update`, then `claude plugin marketplace update refract && claude plugin update refract@refract`, then `refract restart`. From the Python server, follow [Move from the Python server](#move-from-the-python-server) for the server.
3. Delete the old `<REFRACT_HOME>/ws/` folders by hand. No command removes them. Copy any change that you still need out of a folder first.

On its first start, the daemon backs up the schema 12 database to `refract.db.12.bak` and migrates it to schema 13 in place.

## MCP tools

The daemon serves MCP at `http://127.0.0.1:8765/mcp`. Ten self-describing MCP tools cover the job lifecycle, host jobs, the plan board, and hook progress:

| Tool | Purpose |
| --- | --- |
| `submit` | Queue a job with an agent and a prompt, or pass `from_job` to copy a finished job. With `from_job`, set only `target`, `fresh`, and `reasoning`, and never combine `from_job` with `review_of`. Pass `reasoning` to override the profile or target reasoning level for every attempt. Pass `review_of` with 1 to 16 distinct terminal job IDs to exclude their attempted backend and model from a review job. Pass `phase` to bind the job to that phase of the board whose slug equals `session`. |
| `wait` | Block until any of 1 to 16 listed `job_ids` finishes or asks a question; `timeout_s=0` reads a job at once |
| `cancel` | Stop a queued or running job; returns `cancel_status`. A host job closes as `cancelled` at once; then stop the agent in the host. |
| `answer` | Reply to a worker's pending question. Pass `question_id` from `pending_question`; a question ID that is no longer open returns `invalid_state`. |
| `list` | Active and recent jobs, agents, and profiles for a project. `profiles.agents` maps each available profile to its sorted agent names, including inherited agents. The oldest `recent` rows make room for this map. The server omits the map when it does not fit the response limit without them. |
| `board_read` | List the boards of a project, or read one board: state, phases, claims, checkpoints, debt rows, and a page of post headers after a post ID. `post_ids` (at most 20) returns full bodies. `view="journal"` with `phase` returns `{phase, jobs, posts}`. |
| `board_write` | Create a board, or change its state, a phase, the claims, or the debt rows. `op` is `create`, `state`, `phase`, `claims`, `release`, `debt_add`, or `debt_remove`. Every change except `op=create` needs `expected_revision`. |
| `board_post` | Append a Coordinator post: `prompt`, `note`, `journal`, `review`, `message`, `decision`, or `result`, with optional mentions. It rejects `question` and `answer`. |
| `checkpoint` | Capture, diff, or restore the project files of a board. `op` is `capture`, `diff`, or `restore`. |

Separate from the five job tools (`submit`, `wait`, `cancel`, `answer`, `list`) and the four board tools, `publish_progress(path, title, steps)` is a hook-only write tool for the Claude Code progress hook to publish Coordinator checklists to the dashboard (`title` non-blank up to 80 characters, `steps` 1 to 12 items). Coordinators must not call `publish_progress`.

The same URL serves two protocol generations. Requests for protocol 2026-07-28 are stateless: there is no `initialize` call and no session. Clients from 2025 call `initialize` and receive an `Mcp-Session-Id` session. Those sessions do not expire while idle. Refract advertises no change notifications and no resource subscriptions, and `subscriptions/listen` is refused. For protocol 2026-07-28 only, `tools/list` carries a cache hint of 5 minutes with private scope. Responses to 2025-era clients carry no cache hint.

In Claude Code, `wait` can return an MCP task. Claude Code delivers the result when a job finishes or asks a question. Clients without the tasks extension keep the blocking behavior.

Jobs are admitted first in, first out, up to `max_jobs` across all projects. Several jobs in one project can run at once and edit the same checkout. Jobs that share a project, session, and agent run one at a time. The server chooses the session key of a board phase job when it admits the job, from the board state, and stores the key on the job. By default, the phase jobs of one plan share the session key `<slug>:phase:*` for each agent, so a sequential phase continues the worker session of the phase before it, and these jobs run one at a time. A phase job gets its own session key `<slug>:phase:<N>` only when the phase is in a board `wave` of two or more phases. Jobs of different phases with their own keys can run at the same time. A `from_job` copy keeps the session key of its source job, and a host job stores no session key. `submit` rejects a `session` that contains `:phase:` with `invalid_request`. A phase job admitted before schema 12 has no stored key and keeps the session key `<slug>:phase:<N>`.

`wait` returns `{job, result, truncated, result_path, pending_question, failure_kind, error, next_target, model, duration_ms, tokens, attempts, steps}`; `steps` is the latest attempt's step list or null, `error` is the worker or server error text of a failed, cancelled, or interrupted job (redacted and cut to at most 2000 characters, and a cut error ends in `... [error text cut]`) and null otherwise, `job.reasoning` is the requested override, and each `attempts` entry carries `reasoning` (the effective level of that attempt). `list` returns `{active, recent, agents, profiles}`; each active row includes `steps` (`{done, total, current}` or null), terminal rows omit `steps`, and `agents` lists each agent name that a profile maps. A response stays below 9,000 UTF-8 bytes. A longer result is truncated and carries `truncated: true` and `result_path`; read the full text from that file. `cancel` returns `{job, cancel_status}`, where `cancel_status` is `terminated` for a queued job, `requested` for a running job, and `already_terminal` for a finished job, which is never changed.

### Plan boards

One board exists for each project and plan slug. The slug is also the job `session`; the server scopes it to `<slug>:phase:*` or `<slug>:phase:<N>` for each board phase job, as the job scheduling rules above describe. A board holds:

- a state object and a status: `ACTIVE`, `BLOCKED`, or `DONE`. Every write sends `expected_revision`, and a stale revision returns `invalid_state`. The state key `session` is `long-lived` or `auto`, and a missing key reads as `long-lived`.
- one row for each phase with its files, dependencies, status, checkpoint IDs, and job IDs. The status is `todo`, `implementing`, `implemented`, `reviewing`, `done`, `blocked`, or `requeued`.
- file claims for each phase. Overlapping claims of two phases are rejected. On Windows and macOS, claims compare paths without letter case.
- debt rows: `board_write op=debt_add` takes `{phase, item, owner}` and `op=debt_remove` takes `{id}`. `board_read` lists them. `op=state` rejects the keys `debt` and `completed_phases` with `invalid_request`.
- append-only posts with mentions `phase:<N>`, `job:<id>`, `role:<name>`, or `all`.
- checkpoints: snapshots of the project files, stored as described in [`[checkpoint]`](#checkpoint).

Each phase row also holds `summary`, `spec_status`, and `quality_status` (`PASS`, `PASS_WITH_DEBT`, `FAIL`, or null for not set). The Coordinator sets them with `board_write op=phase`, and completes a phase with `status=done` and `summary`.

Posts have 9 kinds: `prompt`, `note`, `journal`, `review`, `message`, `decision`, `result`, `question`, and `answer`. Workers post only `note` and `message`, and `board_post` rejects `question` and `answer`. The server writes:

- a `result` post for each succeeded board job, with the job reply. It writes one for each job. A reply above 64 KiB is cut, and the last line names the job ID. A job that does not succeed gets none. The Coordinator writes `result` only for a phase that it implements itself.
- a `question` post, authored `job:<id>`, when a job asks with `refract ask`.
- an `answer` post after an accepted answer, authored `coordinator` for the MCP `answer` tool and `user` for a dashboard answer, that mentions `job:<id>`. An expired question gets none.

A job without a board phase gets no `result`, `question`, or `answer` post. Old `journal` posts stay, and the plugin writes no new ones.

`board_read` returns post headers (`id`, `phase`, `kind`, `author_kind`, `author_job_id`, `mentions`, `created_at`, `size_bytes`, and `first_line` of at most 160 bytes) and no bodies. `post_ids` returns full bodies. `view="journal"` with `phase` returns the phase row, its jobs with state, target, model, times, and tokens, and the phase post headers. A response over the limit spills to a `.json` file at `result_path`.

The server sets each post author from the worker token or the MCP caller, never from the body. It rejects a worker post that contains the worker's token and redacts other bodies. Posts are untrusted data: the `prompt` post of a phase is the only instruction source for its worker.

`checkpoint(op="diff")` writes a unified diff to `REFRACT_HOME/diffs/<id>.patch` and returns its path, the changed paths with the phase whose claim covers each one, and the unclaimed paths. `checkpoint(op="restore")` refuses while a project job is queued or running, and refuses unless each path matches the `expected` checkpoint. It captures a `pre-restore` checkpoint first. A restore is the only Refract write to the project files.

`refract watch` prints one line for each post that mentions `role:coordinator`. Refract never deletes a board or a checkpoint on its own.

### Host jobs

A host agent, a teammate or a sub-agent, runs as a board job like an external worker. The Coordinator writes the line `[refract-job plan=<slug> phase=<N> role=worker|review]` in the launch prompt or in the `SendMessage` text. The plugin hook `refract-host-job.py` opens the job with `POST /host-jobs/open`, replaces the line with `Refract job ID: <id>`, and closes the job with `POST /host-jobs/close` when the reply holds an ERP or review block. The same line with `role=review` in the arguments of a `/code-review` Skill call also opens a job: the line becomes `Refract job ID: <id> (code-review)`, and any final reply of that review closes the job. Both routes need the daemon token and a loopback client, also in remote mode. The agent runs `refract board prompt|context|post`, `refract ask`, and `refract update-steps`, each with `--job <id>`. The job has `owner = host` and a null process group. It uses no scheduler capacity and does not block an external job of the same project, session, and agent. It counts in live job lists, `shutdown_if_idle`, the checkpoint restore guard, and `review_of`. Stats count it as a job and skip it in token, failover, and new-session metrics.

- The token goes to `<REFRACT_HOME>/host-tokens/<job-id>` with mode 0600 in a directory with mode 0700 (the mode has no effect on Windows). No tool response, log, or post holds it. Any process of the same OS user can read the file, as it can read `daemon.json`.
- `[daemon] host_job_lease_s` (default 3600) is the lease. It ends that long after the last worker call with the token or the last change of a sub-agent transcript of the session. Past it, the job and its attempt become `interrupted`, and the server revokes the token, deletes the file, and expires an open question. A daemon restart also marks host jobs `interrupted` and deletes all old token files. `interrupted` does not prove that the agent stopped.
- `cancel` and dashboard Cancel close a running host job as `cancelled` and revoke its token. Then stop the agent in the host. Dashboard Retry and `submit(from_job=<host job>)` are refused.
- `review_of` accepts a host job ID. It compares the backend `claude` and the exact model. The close records the resolved model of the agent in place of the alias.

### MCP authentication

MCP bearer authentication is opt-in (`[daemon] mcp_auth = false` by default). When `mcp_auth = true`:

- On start, the daemon creates `~/.refract/mcp_token` once (`0600` on POSIX; inherited folder ACL on Windows) and reuses it across restarts.
- `~/.refract/daemon.json` gains an `mcp_token` key only while `mcp_auth = true`. Its `token` key stays fresh on every start for ownership and `/dashboard/api/shutdown`.
- Requests to `/mcp` must send `Authorization: Bearer <token>` (compared with `hmac.compare_digest`); missing or invalid headers return HTTP 401. When `mcp_auth = false`, the `Authorization` header is ignored.
- With `remote_access = false`, `/ask`, `/dashboard`, and `/dashboard/api/*` do not use the MCP bearer token. With `remote_access = true`, a client that is not loopback logs in to the dashboard with the same token; see [Remote access](#remote-access). `refract status` still reports running when `/mcp` answers 401.

Host support when `mcp_auth = true`:

| Host | Behavior |
| --- | --- |
| Claude Code | Set `refract_token` in `/plugin configure refract@refract`, then restart Claude Code. Claude Code stores the token in its credential store. |

### Remote access

`refract serve` binds `[daemon].host` (default `127.0.0.1`). A host that is not loopback needs `remote_access = true` under `[daemon]` in `~/.refract/config.toml`. `remote_access` defaults to `false`. With `false`, `refract serve` exits with status 2 and prints `Refusing to bind host '<host>': a host that is not loopback needs [daemon].remote_access = true in config.toml.` With `true`, any host is accepted, such as `0.0.0.0` or `::`. There is no `--allow-remote` flag. A change needs a daemon restart.

```toml
[daemon]
host = "0.0.0.0"
remote_access = true
```

The default MCP URL stays `http://127.0.0.1:8765/mcp`. Local clients (`refract status`, `refract stats`, the `refract stop` probes, worker `REFRACT_ASK_URL`, and the `daemon.json` host) connect to `127.0.0.1` when the bind host is `0.0.0.0`, and to `::1` when it is `::`.

On first start in remote mode, the daemon creates `~/.refract/mcp_token` as it does for `mcp_auth = true`. The token is the only secret. `REFRACT_HOME` moves the file with the state directory.

| Route | Loopback client with a loopback Host | Client that is not loopback, `remote_access = true` |
| --- | --- | --- |
| Dashboard shell and assets, `GET /dashboard/api/session`, `POST /dashboard/api/login`, `POST /dashboard/api/logout` | Open | Open without a session |
| Every other dashboard API route, `GET /dashboard/api/events`, boards, job actions, and dashboard session question routes | Open | Needs a valid `refract_session` cookie, else HTTP 401 with code `login_required` |
| `/mcp` | Follows `mcp_auth` | Needs `Authorization: Bearer <mcp_token>` |
| `/ask`, `/steps`, `/board/*`, `/session-ask*`, `/dashboard/api/shutdown` | Open | HTTP 403 |

A loopback client with a Host header that is not loopback gets HTTP 403 on the worker routes and the dashboard routes in every mode. On `/mcp` in remote mode, it must send the bearer token like a client that is not loopback. The worker routes and `/dashboard/api/shutdown` stay loopback-only in every mode.

Login:

- The dashboard shows a login screen with one password field to a client that is not loopback and has no session. Enter the content of `~/.refract/mcp_token` on the daemon host. A loopback browser sees no login screen.
- `POST /dashboard/api/login` takes JSON `{"token": "<mcp_token>"}`. A correct token returns HTTP 204 and sets the cookie `refract_session` (`HttpOnly`, `SameSite=Strict`, `Path=/dashboard`, `Max-Age=604800`; the daemon sets no `Secure` attribute, also behind a reverse proxy with TLS). A wrong token returns HTTP 401 with code `invalid_token`. Login and logout use the dashboard CSRF rule. In remote mode, an Origin that is not loopback is accepted only from a client that is not loopback, and only when its scheme, host, and port equal the request.
- A session lasts 7 days and lives in daemon memory, so a daemon restart ends every session. The dashboard shows a **Log out** control for an authenticated remote session. `POST /dashboard/api/logout` ends the session and clears the cookie.
- The login has no rate limit. The token has 256 bits.
- To rotate the token, delete `~/.refract/mcp_token` and restart the daemon. The daemon creates a new token, and every client must use it, including `REFRACT_TOKEN` or `refract_token` for the plugin.

Security notes:

- The daemon serves plain HTTP and has no TLS. Plain HTTP exposes the token and the session cookie to anyone on the network path. Reach the daemon through a VPN or an SSH tunnel. A reverse proxy with TLS serves `/mcp` with the bearer token, but not the dashboard login: the daemon sees an http request, so it rejects an `https` Origin with HTTP 403 and code `csrf_rejected`.
- A reverse proxy on the same host as the daemon must send `X-Forwarded-For`, and needs `remote_access = true`. The daemon treats a request from its own host that carries this header as a client that is not loopback. With `remote_access = false`, such a request gets HTTP 403. Without the header, the daemon treats every proxied client as loopback, and the loopback rule applies to it.
- Anyone who has `mcp_token` can log in to the dashboard, cancel and retry jobs, and call `/mcp`. Keep the file private and share it only with people who may control the daemon.

### Recovery and Routing

- `submit(from_job=X)` runs a finished job again. The source job must be terminal and not pruned. Without `target`, the new job pins the source job's stored `next_target` when that target is still in the profile. Otherwise it uses the target after the source job's last attempt in profile order; with none left, the error is `targets_unavailable`. `next_target` comes from the route order that the daemon computed at job start. `target`, `fresh`, and `reasoning` are the only other parameters. `fresh` defaults to null. Without `from_job`, null means false. With `from_job`, omitting `fresh` copies the source job's value, and an explicit `fresh=false` overrides a source job that used `fresh=true`. With `from_job`, an empty `reasoning` copies the source job's override; a non-empty value replaces it and is validated again against the resolved or pinned target.
- `submit(review_of=[...])` excludes each review target whose `backend` and `model` match any attempt, including failed attempts, of a listed job. For `agy`, Refract compares base model names with the trailing reasoning level suffix removed, so a review excludes every level variant of an attempted `agy` model. Other backends compare `(backend, model)` exactly; an empty `model` matches only another empty `model` on the same backend, and reasoning level does not matter. An empty list equals an omitted `review_of`. A non-empty list holds 1 to 16 distinct non-empty job IDs, or admission returns `invalid_request`. Passing `review_of` with `from_job` also returns `invalid_request`. A listed job may belong to any project, such as a wave worktree of the same repository. An unknown job returns `unknown_job`. A non-terminal listed job returns `invalid_state`. A listed job with no attempts excludes nothing. When every review target is excluded, admission returns `agent_unrouted` naming `review_of` and the excluded targets. `submit(from_job=X)` on a review job applies the stored `review_of` exclusion again against the current profile, and pinning an excluded `target` returns `invalid_request`.
- When an attempt is `replay_safe`, the server recovers inside the same job and records one `attempts` row per step. A failure that matches `retry.codes` or `retry.patterns` retries on the same target. `context_overflow` opens one fresh session. A `transient` or `target_fatal` failure falls back to the next eligible target. The `attempts.reason` values are `initial`, `retry`, `fresh_session`, `fallback`, and `resume`.
- An attempt is `replay_safe` only when the target streams events, no `tool.started` event occurred, and the worker asked no question. A failed attempt that is not `replay_safe` gets one silent resume for each job. The resume runs on the same target, continues the failed attempt's own backend session, and sends the fixed `RESUME_PROMPT`. It runs only when `failure_kind` is `transient`, the target streams events, the driver reported a session ID, the error is not `timeout` or `idle_timeout`, and the provider is not quota gated. A quota gated provider writes a `routing.resume_gated` log event and skips the resume. The resume is one `attempts` row with `reason` `resume`, and nothing follows it. Otherwise, or when the resume fails, the job ends with `failure_kind`, plus `next_target` when one remains. Inspect the checkout before calling `submit(from_job=...)`.
- An open circuit skips a target until its cooldown ends. When no target is available, the error is `targets_unavailable` with `retry_after_s`.
- Errors return `code`, `message`, and `next_action`. `invalid_request` means the arguments did not match the schema or named an unknown target.

### Restart policy

On daemon start, `running` jobs become `interrupted`, `open` questions become `expired`, and `queued` jobs resume. Refract never re-runs an interrupted job by itself. The Coordinator calls `submit(from_job=...)` to run it again. A blocked `wait` sees the new state on its next DB read.

On start, a database with `user_version` 1 to 12 is migrated in place to schema 13, one step at a time. Before each migration step, Refract copies the database, with its `-wal` and `-shm` files, to `refract.db.<user_version>.bak`. A database with any other `user_version` besides 13 is retired: Refract copies it and its `-wal` and `-shm` files to `refract.db.<user_version>.bak`, removes the old files, and creates a new schema 13 database. Existing `.bak` files are never overwritten or deleted, and old job history from a retired database does not appear in the dashboard.

The full contract for Coordinator agents is in [`tool-contract.md`](../plugin/skills/coordinating-work/references/tool-contract.md).

## Worker questions

Each worker gets `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN` in its environment. A host agent has neither, so it passes `--job <id>` instead; see [Host jobs](#host-jobs). Running `refract ask "<question>"` blocks until the Coordinator calls `answer` or `ask_timeout_s` passes. Running `refract update-steps` reads `{"steps":[{"title":str,"status":str}]}` as UTF-8 bytes from standard input and posts `{token, steps}` to `/steps` derived from `REFRACT_ASK_URL` (1 to 12 steps; status in `pending`, `in_progress`, `done`, `skipped`, `failed`; non-blank title up to 80 characters with no control characters). Unchanged step lists skip the database write and the `steps` hub event. A new attempt starts with no steps, `submit(from_job=...)` does not copy steps, and 7-day content pruning clears `steps`. The worker's tool shell must have `refract` on `PATH`.

`refract serve` removes `REFRACT_TOKEN` from its environment at startup, and target `env` rejects `REFRACT_TOKEN` alongside `REFRACT_ASK_*` keys, so workers do not inherit `REFRACT_TOKEN` through the process environment. Workers still run as the same local user and can read `~/.refract/daemon.json`.

## Session questions

Claude Code sessions can send questions to the dashboard and, when configured, Telegram. The first complete answer wins. The hooks are disabled for Refract worker jobs and when `REFRACT_DISABLE` is set to `1`, `true`, or `yes`.

- The Refract pane module relays each `AskUserQuestion` call. The question appears in the terminal, on the dashboard, and in Telegram at the same time, and the first answer wins. A terminal answer closes the question on the dashboard and in Telegram. If the daemon is unavailable or `[daemon] session_ask_timeout_s` expires, only the terminal dialog stays open.
- The `Stop` hook uses `asyncRewake` to send the last assistant message as a reply request. A dashboard or Telegram reply wakes the session. It waits up to 3540 seconds in the background. The dashboard shows it immediately; Telegram notification is delayed 120 seconds.
- The `UserPromptSubmit` hook closes open requests when the user types in the terminal.

With the default `relay_mode` of `hooks`, open requests use a 60-second lease, renewed by the waiting hook. Tool questions are eligible for Telegram notification immediately. Set `[telegram] user_id` and `REFRACT_TELEGRAM_BOT_TOKEN` to enable the bot. `refract serve` reads the token once at startup and removes it from its environment before workers start.

### Channel research preview

Set `relay_mode` to `channel` in `/plugin configure refract@refract`, then restart Claude Code with:

```bash
claude --dangerously-load-development-channels plugin:refract@refract
```

The Stop hook posts the reply request without waiting. Dashboard replies and replies from the configured Telegram user arrive as channel events. Claude can send a message with the channel `reply` tool. The channel reads `CLAUDE_CODE_SESSION_ID` and has no session ID fallback. A missing or empty ID leaves it idle. If `/clear` changes the session ID, restart Claude Code with the same command to bind the channel to the new session. Events are not delivered when the channel is not loaded.

In channel mode, tool permission requests appear on the dashboard and in Telegram. Choose Allow or Deny. The local terminal prompt remains available. Permission previews can contain commands, paths, file contents, or secrets.

The hooks use `ask_token` in `daemon.json` for `POST /session-ask`, `POST /session-ask/{ask_id}/wait`, and `POST /session-ask/close`. The dashboard uses `GET /dashboard/api/session-questions` and `POST /dashboard/api/session-questions/{ask_id}/answer`.

Telegram bot chats are cloud chats and are not end-to-end encrypted. Questions can contain paths, code, or secrets. The last assistant message can also contain file contents; the 120-second delay does not remove this exposure. If a session can contain beneficiary or health data, a qualified person must approve this workflow before use. Browser CSRF checks do not prevent a local process from answering a session question.

## Dashboard

Open `http://127.0.0.1:8765/dashboard/` while the daemon runs. A left sidebar at 1024 px and wider, and a sticky top bar below that, links **Overview** (`/dashboard/`), **Jobs** (`/dashboard/jobs` and `/dashboard/jobs/<id>`), **Boards** (`/dashboard/boards` and `/dashboard/boards/<id>`), and **Memory** (`/dashboard/memory`). It displays a `Live` or `Reconnecting` status indicator for the `GET /dashboard/api/events` stream. `/dashboard/` with a console filter parameter (`state`, `project`, `repo`, `agent`, `target`, `q`, or `cursor`) redirects to `/dashboard/jobs` with the same parameters, and unknown `/dashboard/...` paths redirect to `/dashboard/`. The former `/dashboard/insights`, `/dashboard/targets`, and `/dashboard/usage` paths are unknown paths, so they redirect to `/dashboard/`; the server still returns the app page for them. `/dashboard/boards` lists every board, the open boards first and then one collapsed `Done` group for each repository, and `/dashboard/boards/<id>` shows one board, with a link back to Overview and the Boards link marked current. The Overview page starts with one counts line: `Running plans`, the Coordinator plans that are not finished, `Errors in 24 h`, and `Active boards`, the boards that are not `DONE`, with a badge that counts the `BLOCKED` boards. Below it come, in this order, Waiting for you, Recent failures, Now running, and Open boards. Waiting for you is one list of session questions, pending questions, and near-timeout jobs, with the nearest deadline first. Each job item shows its status, agent, repository folder name with the full path on hover, title, job ID, target, age, and a `Details` link. Recent failures shows the newest 3 failures of the last 24 hours that are not dismissed, with a link to the failed jobs. Each failure shows its cause from `failure_kind` and `error_head`, or `Cause unknown`. Each session question and each pending question with a deadline shows `closes in 8m 12s` on the server clock, updated every second, and `closing` at the deadline. A session question can close sooner when its session stops waiting or gets an answer in another place. Open boards lists every plan board that is not `DONE`, grouped by project. Each row shows the slug, a status badge, `Phase <N>: <title>` or `No current phase`, `x of y phases done`, and an `Open board` link to `/dashboard/boards/<id>`. Overview shows no charts, targets table, quota cards, or time range picker; `GET /dashboard/api/stats` and `GET /dashboard/api/targets` stay for `refract stats` and tooling. The Now running panel shows one group for each Coordinator progress list (title, the current step, `N of M steps done` with a progress bar, an `Open console` link to the Jobs console filtered to the plan's repository, an `Open board` link when exactly one board of that repository is not `DONE`, one metadata line, and step list, where the leading done or skipped steps fold into one row such as `Steps 1 to 6 done` that starts collapsed), in the order the server sends them, and keeps a group while no job matches it. Each step list sits under a collapsible `Steps` summary that starts expanded and keeps its open or closed state while the overview refreshes. Each group has a close button that calls `POST /dashboard/api/progress/close` with `repo_root` and `updated_at`. The server removes the progress list for every viewer only when `updated_at` still matches, and returns `{"closed": true}`, else `{"closed": false}`. A closed list appears again at the next progress update from its Coordinator session. The server removes a finished progress list 10 minutes after `finished_at`, and an unfinished list 60 minutes after its last update, for example when its Coordinator session stopped mid-run. The metadata line shows the full repository root with the last folder name always visible (the parent part truncates when long), the Git branch when known, and the elapsed time of the current Coordinator run. Elapsed time updates every second while the run is not finished, also when no job is active, and stays at `finished_at` minus `first_seen_at` after the run finishes. A queued or running job belongs to the first list that has an `in_progress` or `pending` step and whose repository root equals the job's `project_root`, else to the first such list whose main repository root equals the job's `repo_root`. Paths compare while ignoring backslashes and trailing slashes, and a missing root never matches. Inside a list, a job whose branch ends in `phase-<NN>` appears under the step whose title starts with `Phase <N>` for the same number. Otherwise it appears under the only `in_progress` step, or under the first `pending` step when no step is in progress. The other jobs of the list appear in a `<title> jobs` table below its steps, for example during a wave with several steps in progress. These nested jobs sit under a collapsible `Jobs <count>` summary that starts expanded and keeps its open or closed state for each repository root while the overview refreshes and when the jobs move to another step. A `Phase <N>` step table that holds `phase-<NN>` jobs and the card-level table each keep their own open or closed state. Jobs with no matching list, including jobs with no `project_root`, appear in a table below the groups, and that table is hidden when it has no jobs. Every job row, nested or not, shows elapsed time, step progress, and server-clock-adjusted time left (flagging jobs at or below 20% of `timeout_s`). Every page polls `GET /dashboard/api/boards` every 30 seconds. The boards also refresh on `board` server events and on every job event except a step update. The quota strip in the sidebar shows each provider's 5h window, or its fullest window when it has no 5h window, as percent used, has no link, and polls `GET /dashboard/api/quotas` every `poll_interval_s` seconds from the response, or every 5 minutes when the response has no `poll_interval_s`. The job list query runs only on console routes. The Jobs console fills the viewport below the navigation bar (`100dvh`) with no document scroll so only the job list panel and active detail tab content scroll independently, keeps a fixed job detail header (the job title as the heading, state badge, the job ID and the worker session ID with a Copy button (`Session not recorded` when the job has none, nothing for a host job) with agent and target, actions, a one-line summary with the outcome and the counts of tests, changed files, and warnings that the transcript shows, a `Show details` toggle for the full lists and the result first line, progress strip, and a collapsible `Steps done/total` checklist that starts collapsed; the header takes at most 40% of the panel and scrolls inside itself beyond that) and fixed tab list, preserves transcript scroll position across tab switches while positioning `Jump to latest` inside the detail panel (other tabs reset to the top), groups loaded jobs by repository and worktree (main worktree first, active worktrees by newest job, removed worktrees last and collapsed with a `Removed` label, and `"N loaded"` counts), filters through a Repository select (with indented worktrees setting `repo` or `project`), State/Agent/Target selects, and a unified `Search` input (`q`), shows each job by its title (the server `title`, else the agent and a short ID, with the session or short ID added when two loaded jobs share a title) with state badges, relative times, failure kinds, live transcripts (with All, Messages, Tools, Errors, and Changes filters with counts, runs of tool calls folded into one group, and Expand all and Collapse all), always-rendered Markdown for Prompt and Result, and an `Attempts` tab (`?tab=attempts`) displaying the failover chain and per-attempt metrics with the worker session of each attempt, and lets you cancel a queued or running job, retry a finished job (`Run again` for a succeeded job, `Retry` for the others), and answer jobs from job detail; a host job shows no Retry, because the Coordinator session manages it, and its Cancel closes the job record without stopping the agent, which the host session must stop; retry calls `POST /dashboard/api/jobs` with `from_job`. Overview, Boards, and console queries also poll every 30 seconds, so they stay current when the event stream is closed. When a newer stable release is cached, a closable update banner below the navigation bar shows `Refract <version> is available. Run: refract update` on every view; it polls `GET /dashboard/api/update` every 5 minutes, stores the closed version in browser `localStorage` so it appears again only for a newer version, and hides for the current page session if `localStorage` is unavailable. Dashboard routes accept loopback clients with a loopback Host header. With `[daemon] remote_access = true`, a client that is not loopback also reaches them after a login; see [Remote access](#remote-access).


Read endpoints for the dashboard include:

- `GET /dashboard/api/overview`: live snapshot with UTC `now`, active `counts` (`running`, `queued`), `active` queued and running jobs (ordered by `created_at`, then `id`, with `title`, latest `attempt_seq`, `attempt_started_at`, `timeout_s`, `deadline_at`, `steps` summary, `pending_question` (`question_id`, `text`, and `expires_at`, the UTC time the question times out, or `null` without a deadline), and `repo_root` and `branch`, the main repository root and branch of the job's `project_root`, both `null` for an unmapped root), `coordinator_progress` (the published progress lists, each with `repo_root`, `title`, `steps`, `first_seen_at`, `updated_at`, `finished_at`, `branch`, which is `null` for an unmapped root or a detached HEAD until the background Git worktree map refreshes, and `main_repo_root`, the main repository root of `repo_root`, which is `null` for an unmapped root), and `recent_failures` from the last 24 hours (`since`, full `count`, and the newest 10 failed `jobs`, each with `title`, `error_head`, the first non-empty line of the job error, redacted and cut to 200 characters, or `null`, and `project_root` and `repo_root`, the main repository root, both `null` when unknown); dismissed jobs are not counted or listed.
- `GET /dashboard/api/jobs`: paginated job summaries ordered by `created_at` descending, then `id` descending. Supports `state`, `project`, `repo` (mutually exclusive with `project`; unknown values return an empty page), `agent`, `target`, `q` (case-insensitive substring match across job ID, project root, state, agent, profile, target, and session; up to 200 characters), `cursor`, and `limit` (1 to 200). Each summary includes `repo_root`, `branch`, and `removed` (`null` until the background Git worktree map refreshes every 60 seconds or on an unmapped root). Each summary also includes `title` and `host`. `title` is `<board slug> · Phase <N>: <phase title>` for a job bound to a board phase, else the first non-empty prompt line without Markdown marks, redacted and cut to 80 characters, or `null` when the prompt is pruned. `host` is `true` for a host sub-agent job. `options` includes `states`, `projects` (`{id, root}`), `repos` (`[{root, worktrees: [{project_id, root, branch, removed}]}]`), `agents`, and `targets`.
- `GET /dashboard/api/memory`: `scopes`, the global tier first and then each repository with memory. Each scope has `tier` (`global` or `project`), `key`, `root`, `active` and `superseded` entries (`id`, `kind`, `date`, `confidence`, `title`, `reason`, `pinned`), `unreadable`, the headings of the sections that cannot be read, and `error`, or `null`. A title, date, reason, or heading that the privacy filter refuses is replaced by `(hidden by the privacy filter)`, and secrets in the other titles and reasons are redacted.
- `GET /dashboard/api/jobs/{job_id}`: job detail, including `title`, `host`, `repo_root`, `branch`, and `removed` as in the job summaries, `backend_session_id`, the worker CLI session of the newest attempt that recorded one, or `null`, and `attempts` in `seq` order using the attempt format of MCP `wait` plus each attempt's `backend_session_id`.
- `GET /dashboard/api/boards`: every board as `{id, project, slug, status, current_phase, updated_at, current_phase_title, phases_done, phases_total}`, listed on the Boards page. Overview lists those that are not `DONE`. `current_phase_title` is `null` when the board has no current phase, and `phases_done` counts the phases with status `done`.
- `GET /dashboard/api/boards/{board_id}?after=&limit=`: board state, phases, claims, checkpoints, `jobs` (each job bound to the board in creation order, with `id`, `phase`, `agent`, `state`, `failure_kind`, `created_at`, `started_at`, `finished_at`, `updated_at`, `title`, the `target` and `model` of its last attempt, and `backend_session_id`, the worker CLI session of its newest attempt that recorded one, or `null`), and up to `limit` posts after the post ID `after` (default 200, at most 500). The board page shows a summary strip (status with its meaning, current phase, phase progress with counts by status, job counts, blockers, next action, revision, and update time), a phase timeline that folds the done phases into one `Completed phases (N)` group, the selected phase with its jobs and its journal, the jobs without a phase, an Activity feed that starts with the latest post of the Coordinator, with phase, author, and kind filters, a sort order, and a detail panel that renders the selected post as Markdown (a post by a board job names its author `<agent> · <job title>` with the short job and worker session IDs, and its detail adds the agent, job title, a job link, the worker session ID with a Copy button, the target, and the model), and the checkpoints with a diff form. The diff shows a file list with status and added and removed line counts, each file and hunk in its own fold with old and new line numbers, a warning when the patch is cut, and the raw patch behind a `Raw patch` toggle.
- `GET /dashboard/api/boards/{board_id}/phases/{phase}/journal`: the phase journal, the same `{phase, jobs, posts}` that `board_read(view="journal")` returns. The board page loads it for the selected phase.
- `GET /dashboard/api/boards/{board_id}/diff?base=&target=`: changed paths and the patch between two checkpoints of the board, cut at 256 KiB with a `truncated` flag.
- `GET /dashboard/api/mentions?root=&target=&after=`: posts of the project that mention `target` after the post ID `after`, for `refract watch`.
- `GET /dashboard/api/stats`: local usage analytics for 1, 7, 30, or 365 day windows; see [Stats](#stats).
- `GET /dashboard/api/targets`: target health, circuit breaker state, concurrency, cooldown, probing status, and daemon configuration health.
- `GET /dashboard/api/quotas`: live provider quota readings; see [Quotas](#quotas).
- `GET /dashboard/api/update`: cached update status as `{"update_available": boolean, "latest_version": "X.Y.Z" | null}` with `Cache-Control: no-store`. Makes no network call, compares the cached version in `${REFRACT_HOME:-~/.refract}/update-check.json` against the installed version, and returns `{"update_available": false, "latest_version": null}` when no newer stable version is cached or `REFRACT_NO_UPDATE_CHECK` is set to `1`, `true`, or `yes` in any letter case.

## Quotas

`GET /dashboard/api/quotas` reads live provider quotas from local CLI logins and returns HTTP 200 with `probing`, `providers` in the order `claude`, `codex`, `antigravity`, and `poll_interval_s`, which is the `[daemon]` `quota_poll_interval_s` value. Pass `?refresh=1` to bypass the cache; each provider is still probed at most once every 10 seconds, and other `refresh` values are ignored. The route follows the dashboard access rule in [Remote access](#remote-access).

Probes run when the route is requested and when a job starts and a cached reading is older than `quota_poll_interval_s` seconds, with no background polling. Routing reads these readings to decide which provider is gated; see [Route strategy](#route-strategy). Each provider's reading (including errors) is cached in memory for `quota_poll_interval_s` seconds, 300 by default, behind a per-provider lock (with a 10-second minimum interval for `?refresh=1`). A failed probe after a good reading keeps the last good windows with `stale: true` and their `fetched_at`. Refract reads Claude and Codex credential files only during a probe, keeps no copy, never refreshes tokens, never writes credential files, and never reads the macOS Keychain. For Antigravity, Refract does not read credential files itself; it runs `agy usage --json`, which uses its own login and writes its own log file.

| Provider | Login source | Probe method |
| --- | --- | --- |
| Claude | `.credentials.json` under `CLAUDE_CONFIG_DIR` (default `~/.claude`) | `https://api.anthropic.com/api/oauth/usage` (`api.anthropic.com`, 5 s timeout) |
| Codex | `auth.json` under `CODEX_HOME` (default `~/.codex`) | `https://chatgpt.com/backend-api/wham/usage` (`chatgpt.com`, 5 s timeout) |
| Antigravity | Local `agy` CLI login | Runs `agy usage --json` (20 s timeout) |

The Claude and Codex HTTP endpoints are private provider endpoints, not public APIs, and providers may change or block them without notice; `agy usage --json` output may also change across `agy` releases. HTTP probes refuse redirects and send `User-Agent: refract/<version>`.

Set `REFRACT_QUOTA_PROBE=0` to turn off all quota probes. When disabled, the route reads no credential files, runs no CLI probes, and returns `probing: false` with status `disabled` for every provider. The quota gate in routing then gates nothing.

## Stats

`refract stats` reads the `jobs` and `attempts` tables. Job rows are kept for 365 days. The prompt, result, steps, and transcript are pruned after 7 days, so stats outlast the 7-day job content.

`GET /dashboard/api/stats?days=<1|7|30|365>&tz_offset_minutes=<int>` serves it. `tz_offset_minutes` ranges from -1440 to 1440 and defaults to `0`. A bad value returns HTTP 400.

### Windows and time zone

A window of N days covers the last N times 24 hours from the request time. It is not calendar days. The daily series groups jobs by the caller's local date. `refract stats` sends the local UTC offset. The API uses UTC when you omit it.

### Definitions

| Group | Definition |
| --- | --- |
| Work delegated | Jobs by agent and state, plus a breakdown by profile, agent, target, and state. Worker hours are `sum(duration_ms) / 3,600,000`. Success rate is `succeeded / (succeeded + failed)`. The daily series counts succeeded and failed jobs. |
| Failover saves | `skipped_targets`: succeeded jobs that passed over at least one target. `retries`: succeeded jobs with more than one attempt. `attempts_by_reason`: attempt counts grouped by `attempts.reason`: `initial`, `retry`, `fresh_session`, `fallback`, and `resume`. Succeeded jobs with unknown values count under `unknown_skipped_targets` and `unknown_attempts`, not as zero. Jobs in other states are not counted in either. |
| New sessions | `new_sessions`: attempts that started a new backend (worker CLI) session, counted by `attempts.started_at` in the window `[start, end)`. Running attempts count. `total` is the number of attempts recorded with `attempts.new_session = 1`. `by_target` lists `target`, `backend`, and `sessions`, sorted by `sessions` descending, then `target`, then `backend`. `by_agent` counts by `jobs.agent`, and `by_project` counts by main repository root, with the same keys as `mean_attempt_duration_ms_by_project`. `unknown_attempts` counts attempts recorded before schema 7, which have no `new_session` value. These count as unknown, not as zero. Attempts that continued a session (`new_session = 0`) are in none of these fields. |
| Tokens | Overall `total` plus groupings `by_backend`, `by_model`, and `by_target`: input, uncached input, output, cache read, cache write, job count, and cache hit ratio (`cache_read / (uncached_input + cache_read)`). |

Uncached input is `max(0, input - cache components)`, where the components are those that the backend already counts in `input`. These are `cache_read` for `codex`, and `cache_read` plus `cache_write` for `claude` and `pi`. For `agy` and an empty backend, Refract subtracts nothing. A job that ended before target selection appears as `unassigned`.

### Series

The response adds two top-level fields: `bucket_s`, the bucket size in seconds, and `series`, a list of buckets in ascending `start_s` (UTC epoch seconds). Each bucket has 6 maps and the integer `new_sessions_unknown`. A bucket with no data has 6 empty maps and `new_sessions_unknown` of `0`. The existing fields keep their names and values.

| Map | Bucket time | Key | Value |
| --- | --- | --- | --- |
| `jobs_finished_by_state` | `COALESCE(jobs.finished_at, jobs.updated_at)` | Terminal state: `succeeded`, `failed`, `cancelled`, or `interrupted` | Job count |
| `success_rate_by_target` | `COALESCE(jobs.finished_at, jobs.updated_at)` | Target of the last attempt, or `unknown` | `succeeded / (succeeded + failed)`. A target with no succeeded or failed job is absent. |
| `mean_attempt_duration_ms_by_project` | `attempts.finished_at` | Main repository root, `Removed worktrees`, the raw root on a `RepoMap` cache miss, or `unknown`. | Mean of non-null `duration_ms`. Zero counts. Null does not count. |
| `tokens_by_model` | `attempts.finished_at` | Model of the attempt with the provider prefix removed, or `unassigned` | `total` and `cache_hit_ratio` (see below) |
| `attempts_by_reason` | `attempts.started_at` | `initial`, `retry`, `fresh_session`, `fallback`, or `resume` | Attempt count, running attempts included |
| `new_sessions_by_target` | `attempts.started_at` | Target of the attempt | Count of attempts with `new_session = 1`, running attempts included. `new_sessions_unknown` holds the count of attempts with no `new_session` value. |

Token charts credit tokens to the attempt that used them, not to the job. For each model, `total` is uncached input plus cache read plus cache write plus output. `cache_hit_ratio` is `cache_read / (uncached_input + cache_read)`, or `null` when the denominator is zero. Uncached input follows the per-backend rule above, applied to each attempt. An attempt with no token counts does not count. The token tables credit each job to the model of its last attempt, so a failed-over job can show different totals in a chart and in a table.

`bucket_s` depends on the window. A bucket edge is `floor((utc_epoch_s + offset_s) / bucket_s) * bucket_s - offset_s`, where `offset_s = tz_offset_minutes * 60`. Refract does not round an offset to whole hours. The series covers the window `[start, end)`: the first bucket contains `start`, the last bucket is the last one that starts before `end`, and each bucket counts only events inside the window. The first and last buckets can cover only part of their span.

| Window | `bucket_s` | Bucket count | Bucket count when `end` is on an edge |
| --- | --- | --- | --- |
| 1 day | 3600 | 25 | 24 |
| 7 days | 21600 | 29 | 28 |
| 30 days | 86400 | 31 | 30 |
| 365 days | 86400 | 366 | 365 |

`refract stats` prints the job count, worker hours, success rate, failover saves, and model count. Use `--json` for every field, including `bucket_s` and `series`. The text output reads only the earlier fields and `new_sessions.total`, which it prints as `New worker sessions: <total>`.

### Database schema 13

Schema 13 sets `PRAGMA user_version=13` and removes the tables `workspaces` and `pulls`, the column `jobs.workspace_root`, and the columns `checkpoints.source` and `checkpoints.paths`. It maps the phase status `waiting` to `blocked` and `accepted` to `reviewing`, and `handoff` posts to `message`. It adds the nullable column `jobs.role`, `worker` or `review` for a host job and `NULL` for other jobs. On start, a schema 12 database is backed up to `refract.db.12.bak` and migrated to schema 13 in one transaction, with its `-wal` and `-shm` files.

### Database schema 12

Schema 12 adds the nullable column `jobs.session_key`, the worker session key that the server chose for a board phase job when it admitted the job. It is `NULL` for a job without a phase, for a host job, and for a job recorded before schema 12. A `NULL` key reads as `<session>:phase:<N>` for a phase job and as `session` for other jobs. On start, a schema 11 database is backed up to `refract.db.11.bak` and migrated to schema 12 in one transaction, with its `-wal` and `-shm` files. A database with a `user_version` that no migration step accepts is retired to `refract.db.<user_version>.bak`, with its `-wal` and `-shm` files, and replaced with a new database; see [Restart policy](#restart-policy).

### Database schema 11

Schema 11 adds the tables `workspaces` and `pulls`, the nullable column `jobs.workspace_root`, and the column `checkpoints.source` (`checkout` or `workspace`), and rebuilds `phases` and `posts` so their checks accept the phase statuses `waiting` and `accepted` and the post kind `handoff`. Schema 10 adds the nullable column `attempts.backend_session_id`, the worker CLI session that the attempt resumed or that the CLI reported. It is `NULL` when the CLI reported no session and for attempts recorded before schema 10. Schema 9 added `jobs.owner` (`daemon` or `host`), the `phases` columns `summary`, `spec_status`, and `quality_status`, and the `board_debt` table, rebuilds `posts` for the kinds `result`, `question`, and `answer`, and moves the state keys `debt` and `completed_phases` into rows. Schema 8 added the tables `boards`, `phases`, `posts`, `mentions`, `board_reads`, `claims`, and `checkpoints`, and the nullable columns `jobs.board_id` and `jobs.phase`. Schema 7 added the column `attempts.new_session`, an integer that is `1` when the attempt started a new backend session, `0` when it continued a session, and `NULL` when the attempt was recorded before schema 7. Schema 5 added `resume` to the values that `attempts.reason` accepts, and schema 4 added `attempts.reasoning`. On start, a schema 1 database is backed up to `refract.db.1.bak` and migrated to schema 2, a schema 2 database is backed up to `refract.db.2.bak` and migrated to schema 3, a schema 3 database is backed up to `refract.db.3.bak` and migrated to schema 4, a schema 4 database is backed up to `refract.db.4.bak` and migrated to schema 5, a schema 5 database is backed up to `refract.db.5.bak` and migrated to schema 6, a schema 6 database is backed up to `refract.db.6.bak` and migrated to schema 7, a schema 7 database is backed up to `refract.db.7.bak` and migrated to schema 8, a schema 8 database is backed up to `refract.db.8.bak` and migrated to schema 9, a schema 9 database is backed up to `refract.db.9.bak` and migrated to schema 10, and a schema 10 database is backed up to `refract.db.10.bak` and migrated to schema 11. Each step runs in one transaction and copies the `-wal` and `-shm` files with the backup. After these steps, the schema 11 database migrates to schema 12, and the schema 12 database to schema 13.

## Environment variables

| Variable | Effect |
| --- | --- |
| `REFRACT_HOME` | State directory; default `~/.refract` |
| `REFRACT_URL` | Not used by the Claude Code plugin. Set the `refract_url` plugin option instead. |
| `REFRACT_TOKEN` | Removed from `refract serve` at startup. Set the `refract_token` plugin option for Claude Code instead. |
| `REFRACT_TELEGRAM_BOT_TOKEN` | Telegram bot token; read once and removed from the environment by `refract serve` at startup |
| `REFRACT_LOG_LEVEL`, `REFRACT_LOG_FILE` | Override logging level and path |
| `REFRACT_LOG_MAX_BYTES`, `REFRACT_LOG_BACKUP_COUNT` | Override log rotation |
| `REFRACT_DISABLE` | Turns off the plugin session relay hooks and job monitor for the session |
| `REFRACT_NO_UPDATE_CHECK` | Set to `1`, `true`, or `yes` in any letter case to stop the daemon hourly update check, `refract update --check`, the dashboard update banner, and the update desktop notification |
| `REFRACT_QUOTA_PROBE` | Set to `0` to disable dashboard quota probes on `GET /dashboard/api/quotas` |
| `REFRACT_DESKTOP_NOTIFICATIONS` | Set to `0` to send no desktop notification, whatever `[notifications]` says |
| `REFRACT_TELEGRAM_API_BASE_URL` | Base URL of the Telegram Bot API server; default `https://api.telegram.org`. The tests set it to a local address. |

## Development

The server is in [`server-rs/`](../server-rs). This directory has the dashboard and the black-box tests. `REFRACT_BIN` selects the binary that the tests run. When it is unset, they run the debug build in `server-rs/target/`.

```bash
cargo build --manifest-path ../server-rs/Cargo.toml
uv sync --all-extras
uv run pytest -n auto -q
```

`scripts/run_test_gates.sh` runs the offline checks in layers. From the repository root, run `bash scripts/run_test_gates.sh <gate>`. Run `fast` after an edit, then the gate of the part that you changed. Run `broad` before a push. No gate has a known failure. The times are from Windows 11 with 8 logical processors on 2026-12-29, after the first build.

| Gate | Contents | Time (s) |
| --- | --- | --- |
| `fast` | Rust `config`, `api::mcp`, and `store` tests, four Python test files, and the plugin TypeScript tests when `claude` is on PATH | 30 |
| `rust` | All of `cargo test` | 100 |
| `python` | `uv run pytest -n auto -q -rs` | 389 |
| `web` | Dashboard type check, Biome, Vitest, and bundle check | 104 |
| `plugin` | `plugin/tests/run.sh` | 71 |
| `broad` | `rust`, `python`, `web`, and `plugin` | 664 |

A test module that runs no worker uses the `workerless_daemon` fixture of `tests/contract/conftest.py`. On Windows that daemon starts without the fake CLIs, which saves the PowerShell start of each one.

Tests that call real worker CLIs are marked `live` and skipped by default. Run them with `uv run pytest -m live`.

The dashboard source is in [`web/`](web). `pnpm run build` writes the bundle to `server-rs/crates/refract/dashboard`, which is committed.
