---
layout: default
title: Configuration
nav_order: 4
---

# Configuration

The daemon reads `~/.refract/config.toml`. Set `REFRACT_HOME` to use another state directory. [`config.v4.toml`](https://github.com/sitien173/refract/blob/main/server/config.v4.toml) is a complete example covering every key.

The file must set `schema_version = 4` at the top level. A missing `schema_version` or an unknown key stops the daemon with `config_invalid`, a `loc`, and a fix hint. An unknown `retry.codes` value fails at its `loc`.

The daemon reloads targets and profiles on the next tool call after the file changes. Changes to `[daemon]` `host`, `port`, `max_jobs`, `ask_timeout_s`, or `mcp_auth` need a restart.

## `[daemon]`

| Key | Default | Meaning |
| --- | --- | --- |
| `default_profile` | required | Profile used when `submit` names none |
| `host` | `"127.0.0.1"` | Bind address |
| `port` | `8765` | Bind port |
| `max_jobs` | `4` | Jobs running at once across all projects |
| `breaker_failure_threshold` | `3` | Consecutive failures before a target's circuit opens |
| `breaker_base_cooldown_s` | `60` | First cooldown for an open circuit |
| `breaker_max_cooldown_s` | `900` | Cooldown ceiling |
| `ask_timeout_s` | `300` | How long `refract ask` waits for an answer |
| `mcp_auth` | `false` | Require `Authorization: Bearer <token>` on `/mcp` using `~/.refract/mcp_token` |
| `default_strategy` | `quota-first` | Route strategy for profile entries that omit `strategy`. Accepted values: `quota-first`, `round-robin`, `quota-balanced`, `weighted`, and `least-active`. |

## `[logging]` and `[notifications]`

`[logging]` accepts `level`, `file`, `max_bytes`, and `backup_count`. `file` defaults to `refract.log` under the state directory; set it to `false` to log to stderr. `[notifications].enabled = true` sends a desktop notification when a job finishes. While `refract serve` runs, the daemon also checks for a newer stable Refract release 15 seconds after start and every hour after that, throttled to at most one automatic release check per 24 hours, shared through `${REFRACT_HOME:-~/.refract}/update-check.json`. When `[notifications].enabled = true`, the daemon attempts one desktop notification for each newer version it detects with title `Refract update available` and message `Refract <version> is available. Run: refract update`. It records the claimed version in `${REFRACT_HOME:-~/.refract}/update-notified.json` before attempting delivery, so a daemon restart does not repeat the notice and the daemon does not retry a failed delivery; that file is not written when `[notifications].enabled = false`. Set `REFRACT_NO_UPDATE_CHECK` to `1`, `true`, or `yes` in any letter case to stop the daemon check, the dashboard banner, and the update desktop notification.

## `[[targets]]`

A target is one worker CLI with fixed settings. `id` and `backend` are required. `backend` is one of `codex`, `claude`, `pi`, or `agy`.

| Key | Meaning |
| --- | --- |
| `model` | Model passed to the CLI |
| `reasoning` | Reasoning level, translated per backend |
| `backend_profile` | Codex configuration profile |
| `system_prompt` | System prompt for `pi` and `claude` |
| `args` | Extra CLI options, one token per array item |
| `max_concurrency` | Jobs this target runs at once; default `1` |
| `retry` | `{ attempts, codes, patterns }`: retry a matching failure on the same target. A policy without `codes` or `patterns` retries nothing. |
| `env` | Environment variables for the worker process |

**Important:** Put credentials in each CLI's own login or in `env`. Every target setting except `env` is copied into job records.

The [Backends]({% link backends.md %}) page lists the flags each backend accepts and which ones the `coding_agent_cli` library or Refract owns.

## Retry Codes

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

`retry.patterns` match the error text. The library changed some error messages, so re-check any pattern that matched the old text, for example `backend command exited with status` or `The <backend> CLI was not found on PATH`.

## `[profiles.*]`

A profile maps agent names to targets. See [Agents](#agents). A value can be one target id, an ordered list where later ids are fallbacks, or a table with `targets`, `timeout_s`, `reasoning`, `strategy`, and `weights`. `timeout_s` limits each attempt in seconds. Use `0` for no limit. `reasoning` sets a default reasoning override for that agent in this profile.

```toml
[profiles.base]
impl = "codex-high-code"
review = ["pi-high-review", "claude-opus-code"]
advise = { targets = ["agy-gemini-consult"], timeout_s = 1800 }

[profiles.claude_impl]
extends = "base"
impl = "claude-opus-code"
```

`extends` inherits one parent profile. An agent that no profile in the chain maps fails with `agent_unrouted`.

### Route strategy

The daemon uses `strategy` to order the targets once, when a job starts.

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

The `[daemon]` key `quota_threshold_percent` sets the quota gate threshold. The default is `95`.

A profile with an error does not stop the daemon. The loader reports each error as a profile issue and removes only the broken part:

- An invalid agent entry removes that one agent from the profile. A child profile inherits the issue unless the child maps the agent again.
- A profile that has a cycle, an unknown parent, an invalid `extends` value, or no content is removed. Each profile that extends it is removed too.
- `default_profile` loads if the profile is declared, even when the profile has an issue. An undeclared `default_profile` fails the load.
- `submit` for a removed profile or a removed entry returns `config_invalid`. `list` shows each issue under `profiles.issues`. `refract doctor` lists each issue under `profile_issues` and exits 1.
## Project overrides

A repository can add `.refract/config.toml` with its own `[profiles.*]`. Its `[[targets]]` entries may only add `env` to global targets, matched by `id`.

## Agents

An agent is a name that a profile maps to targets. `submit` takes the agent name and a prompt. Names use lowercase letters, digits, and hyphens. The Refract plugin uses `impl`, `review`, `advise`, and `general`. A profile can map any other name too. An agent that the profile does not map returns `agent_unrouted`. `list` returns each agent name that a profile maps.

The prompt carries all worker instructions. Refract adds one instruction of its own to the worker system prompt. It tells the worker how to report progress steps with `refract update-steps`. Refract adds it only when the worker gets the question channel `REFRACT_ASK_URL`. It uses this channel for each backend:

| Backend | Channel |
| --- | --- |
| `claude` | `--append-system-prompt-file` |
| `codex` | `-c developer_instructions=...` |
| `pi` | `--append-system-prompt` |
| `agy` | `--add-dir` with a folder that holds an `AGENTS.md` file |

The files for one attempt live in `<state>/runs/<job>/<seq>` and are removed when the attempt ends. An `agy` attempt instead uses `<state>/agy-sessions/<key>`, one folder for each worker session, and Refract keeps that folder, because a resumed Agy conversation runs commands in it. Refract writes nothing into a provider home such as `~/.claude` or `~/.codex`. A worker attempt writes nothing into the project checkout.

## Upgrading from 3.x

1. Set `schema_version = 4` in `~/.refract/config.toml` and in each `<repo>/.refract/config.toml`.
2. Rename the profile keys: `implement` to `impl`, `consult` to `advise`, and `other` to `general`. `review` keeps its name. A config with `schema_version = 1` fails with `config_invalid`.
3. Delete `~/.refract/task_guide.json` and any `<repo>/.refract/task_guide.json`. Refract 4 ignores these files.
4. Update the plugin and the server together. A 3.x plugin calls `submit` with `workflow`, and Refract 4 rejects that call with `invalid_request`.

On the first start, the daemon migrates `refract.db` from schema 1 to schema 2 in place. It first copies the database to `refract.db.1.bak`. Old jobs keep their history with the new agent names.

## Environment variables

| Variable | Effect |
| --- | --- |
| `REFRACT_HOME` | State directory; default `~/.refract` |
| `REFRACT_URL` | MCP endpoint the plugin connects to |
| `REFRACT_TOKEN` | Bearer token sent by Claude Code (and optionally Pi) when `[daemon] mcp_auth = true`; removed from `refract serve` at startup |
| `REFRACT_LOG_LEVEL`, `REFRACT_LOG_FILE` | Override logging level and path |
| `REFRACT_LOG_MAX_BYTES`, `REFRACT_LOG_BACKUP_COUNT` | Override log rotation |
| `REFRACT_DISABLE` | Plugin ignores Refract for the session |
| `REFRACT_NO_UPDATE_CHECK` | Set to `1`, `true`, or `yes` in any letter case to stop the plugin update notice and background check, the daemon hourly update check, the dashboard update banner, and the update desktop notification |

Source: [server/README.md](https://github.com/sitien173/refract/blob/main/server/README.md)
