# Refract server

Version 4.1.7 · [Repository](https://github.com/sitien173/refract)

A local daemon that runs coding-agent CLIs as durable jobs. A Coordinator agent submits jobs over MCP. The daemon picks a target from a profile, runs the worker CLI in the project's Git checkout, and stores the session and result.

## Install

```bash
uv tool install "refract @ git+https://github.com/sitien173/refract#subdirectory=server"
```

From a clone:

```bash
cd server
uv sync --all-extras
uv run refract --help
```

## CLI

| Command | Purpose |
| --- | --- |
| `refract serve` | Run the daemon. Flags: `--host`, `--port`, `--log-level`, `--log-file`. |
| `refract doctor` | Check that the state directory is writable and every target executable resolves. |
| `refract status` | Report whether the configured daemon answers and its PID when available. Exit 0 when running, 1 otherwise. |
| `refract stop [--force]` | Stop the daemon when idle. `--force` interrupts running jobs and keeps queued jobs for the next start. |
| `refract restart [--force]` | Stop and start the daemon. `--force` interrupts running jobs; queued jobs remain queued for the restarted daemon. |
| `refract ask "<question>"` | Ask the Coordinator a question from inside a worker job. |
| `refract update-steps` | Read `{"steps":[{"title":str,"status":str}]}` as UTF-8 JSON from standard input and post the worker job's live checklist to `/steps` using `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN`. Prints nothing and exits 0 on success; writes the error to standard error and exits 1 on failure. |
| `refract tui` | Open the terminal UI with five tabs (`1` to `5`): Overview (default; live running workers with steps and latest output, plus `x` cancel, `t` retry, `a` answer, and `enter` to open on Jobs), Jobs (list, filter, detail, live transcript, cancel, retry, and answer), Events (live log of daemon job events since connecting, last 1,000 lines), Insights (success rate, worker hours, jobs by state and agent, failover saves, and tokens by backend, model, and target over 1, 7, 30, or 365 days), and Daemon (state, `doctor` output, target health, config state, and start, stop, force stop, or restart). Needs the `tui` extra: `uv tool install "refract[tui] @ git+https://github.com/sitien173/refract#subdirectory=server"`. |
| `refract update [--check]` | Check for the latest Refract release and print the server and per-host update commands (`--check` updates the 24-hour cache quietly). |
| `refract install -p <host> [--scope S] [--dry-run] [--source SOURCE]` | Install the plugin through each host's own CLI, except `agy-ide`, which Refract installs by copying files itself. `-p` takes `claude`, `codex`, `agy`, `agy-ide`, `pi`, or `all`, as a comma list or repeated. `--scope` is `user`, `project`, or `local`: `claude` accepts all three, `pi` and `agy-ide` accept `user` and `project`, `codex` and `agy` accept `user` only. `agy-ide` copies to `~/.gemini/config/plugins/refract/` for `user` and to `<cwd>/.agents/plugins/refract/` for `project`, and, for a remote `--source` or none, it shallow-clones the repository to a temporary directory, which needs `git` on PATH. `--dry-run` prints the host commands, or for `agy-ide` the file operations, without running them. `--source` is a plugin path or URL; the default is the GitHub repository. Exits 0 when every host succeeded or was already installed, 1 when a host failed, a named host is not on PATH or, for `agy-ide`, not found, `-p all` found no host, another install holds the lock, or the lock file cannot be opened, and 2 for a usage error or unsupported scope. |
| `refract uninstall -p <host> [--scope S] [--dry-run]` | Remove the plugin through each host's own CLI. For `agy-ide`, it deletes the copied directory only when Refract's ownership marker in it names that same path, and refuses an unmarked directory or a link. Takes the same `-p`, `--scope`, and `--dry-run` options and returns the same exit codes. |
| `refract stats [--days N] [--json]` | Show local usage stats. `--days` is `1`, `7`, `30`, or `365`; the default is `7`. `--json` prints the API response unchanged. Needs a running daemon. |
| `refract telegram` | Run the read-only Telegram mini app gateway on `<host>:<port>` (default `127.0.0.1:8766`) and the bot alert worker. Needs `REFRACT_TELEGRAM_BOT_TOKEN` and `[telegram]` in the global config (`~/.refract/config.toml`, or `$REFRACT_HOME/config.toml` when `REFRACT_HOME` is set). See [Telegram mini app](#telegram-mini-app). |

> [!WARNING]
> MCP authentication is off by default (`[daemon] mcp_auth = false`). Set `mcp_auth = true` to require a bearer token on `/mcp`. `refract serve` refuses a non-loopback host and has no override flag. `/mcp` rejects a request with a non-loopback Host or Origin.

## Configuration

The daemon reads `~/.refract/config.toml`. Set `REFRACT_HOME` to use another state directory. [`config.v4.toml`](config.v4.toml) is a complete example covering every key.

The file must set `schema_version = 4` at the top level. A missing `schema_version` or an unknown key stops the daemon with `config_invalid`, a `loc`, and a fix hint.

The daemon reloads targets and profiles on the next tool call after the file changes. Changes to `[daemon]` `host`, `port`, `max_jobs`, `ask_timeout_s`, or `mcp_auth` need a restart.

### `[daemon]`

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
| `quota_threshold_percent` | `95` | Quota percent used, from 1 to 100, at which a provider's targets move to the end of a job's route order |

### `[logging]` and `[notifications]`

`[logging]` accepts `level`, `file`, `max_bytes`, and `backup_count`. `file` defaults to `refract.log` under the state directory; set it to `false` to log to stderr. `[notifications].enabled = true` sends a desktop notification when a job finishes. While `refract serve` runs, the daemon also checks for a newer stable Refract release 15 seconds after start and every hour after that, throttled to at most one automatic release check per 24 hours, shared through `${REFRACT_HOME:-~/.refract}/update-check.json`. When `[notifications].enabled = true`, the daemon attempts one desktop notification for each newer version it detects with title `Refract update available` and message `Refract <version> is available. Run: refract update`. It records the claimed version in `${REFRACT_HOME:-~/.refract}/update-notified.json` before attempting delivery, so a daemon restart does not repeat the notice and the daemon does not retry a failed delivery; that file is not written when `[notifications].enabled = false`. Set `REFRACT_NO_UPDATE_CHECK` to `1`, `true`, or `yes` in any letter case to stop the daemon check, the dashboard banner, and the update desktop notification.

### `[telegram]`

Optional table for `refract telegram`. It is allowed only in the global config file (`~/.refract/config.toml` by default, or `$REFRACT_HOME/config.toml` when `REFRACT_HOME` is set), not in a project `.refract/config.toml`. The daemon accepts and ignores it. Put the bot token in `REFRACT_TELEGRAM_BOT_TOKEN`, never in `config.toml`.

| Key | Default | Meaning |
| --- | --- | --- |
| `user_id` | required | Positive integer Telegram user ID allowed to open the mini app and receive alerts |
| `public_url` | required | Public HTTPS URL of your tunnel; must start with `https://`, with no userinfo, `?`, or `#` (trailing slashes are removed) |
| `port` | `8766` | TCP port the gateway binds (`1` to `65535`) |
| `host` | `"127.0.0.1"` | IPv4 or IPv6 address the gateway binds, such as `127.0.0.1`, `0.0.0.0`, `::`, or `::1`. Hostnames such as `localhost` are rejected. `::` also accepts IPv4 clients on Linux and macOS but only IPv6 clients on Windows, so use `0.0.0.0` for IPv4 on Windows. Read the Security section before you set a non-loopback value |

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

A profile maps agent names to targets. The starter agents are `worker-implement`, `code-review`, `adviser`, and `general`; a profile can also map a user agent. A value can be one target id, an ordered list where later ids are fallbacks, or a table with `targets`, `timeout_s`, `reasoning`, and `strategy`. `timeout_s` limits each attempt in seconds; `0` means no limit. `reasoning` sets a default reasoning override for that agent in this profile. `strategy` sets how the daemon orders the targets at job start. It is `"quota-first"` (default) or `"round-robin"`.

```toml
[profiles.base]
worker-implement = "codex-high-code"
code-review = ["pi-high-review", "claude-opus-code"]
adviser = { targets = ["agy-gemini-consult"], timeout_s = 1800, reasoning = "high" }
general = { targets = ["codex-high-code", "claude-opus-code"], strategy = "round-robin" }

[profiles.claude_impl]
extends = "base"
worker-implement = "claude-opus-code"
```

`extends` inherits one parent profile. An agent that no profile in the chain maps fails with `agent_unrouted`.

#### Route strategy

The daemon computes the route order once, when a job starts. Each routed job writes one `routing.order` log event. The event has `job_id`, `profile`, `agent`, `strategy`, `order`, and `moved`. Each `moved` entry has `target`, `provider`, and `used_percent`. The execution plan stores `selection.strategy`. A job attempts the targets in the routed order. Moving a target to the end records no attempt row.

- `quota-first` (default): the order is the configured order with the sticky target first for every job. Then the targets of gated providers move to the end, in order.
- `round-robin`: each new job starts on the next target of the entry list. The daemon keeps one in-memory counter for each profile and route agent. The counter resets at daemon restart. A job with `fresh=false` that has a sticky target in the list starts on it and does not advance the counter. Then the same quota gate applies.

The quota gate uses `[daemon]` `quota_threshold_percent`. A provider is gated when its reading has status `ok`, is not stale, and has a window with `used_percent` at or above `quota_threshold_percent`. A window whose `resets_at` is in the past does not count. The providers are `claude`, `codex`, and `antigravity` for `agy` targets. A `pi` target and a target with `env` are never gated. A failed, disabled, or stale reading gates nothing. At job start the daemon probes a provider only when its cached reading is older than 120 seconds. When every target of the job is gateable and uses the same provider, the daemon does not probe, because a gate cannot change the order. A probe can delay a job start by up to 5 seconds, or 20 seconds for `agy`. `REFRACT_QUOTA_PROBE=0` turns the gate off.

A profile with an error does not stop the daemon. The loader reports each error as a profile issue and removes only the broken part:

- An invalid agent entry removes that one agent from the profile. A child profile inherits the issue unless the child maps the agent again. An invalid `reasoning` value outside the union of supported lowercase backend values produces issue code `invalid_reasoning` (`Profile agent has invalid reasoning`) without running any CLI.
- A profile that has a cycle, an unknown parent, an invalid `extends` value, or no content is removed. Each profile that extends it is removed too.
- `default_profile` loads if the profile is declared, even when the profile has an issue. An undeclared `default_profile` fails the load.
- `submit` for a removed profile or a removed entry returns `config_invalid`. `list` shows each issue under `profiles.issues`. `refract doctor` lists each issue under `profile_issues` and exits 1. A config tool refuses a global write that leaves any profile issue, and a project write that adds one. The tool returns `config_invalid`.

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

A repository can also add `.refract/agents` and `.refract/rules`. See [Agents and rules](#agents-and-rules).

### Agents and rules

An agent is a Markdown file that names a worker role. A rule is a Markdown file with instructions that agents share. Refract reads agents from `~/.refract/agents/*.md` and rules from `~/.refract/rules/*.md`. A file in `<repo>/.refract/agents` or `<repo>/.refract/rules` overrides the global file with the same name.

When the daemon starts and the `agents` or `rules` directory does not exist, it creates the directory with the starter files. The starter agents are `worker-implement`, `code-review`, `adviser`, and `general`. The starter rules are `testing`, `coding-style`, and `security`. The daemon never changes a directory that exists.

An agent file starts with frontmatter. The file name without `.md` must equal `name`:

```markdown
---
name: code-review
description: Review a change for correctness, security, and tests.
rules: [testing, security]
---

Review instructions in Markdown.
```

- `name` and `description` are required. Names use lowercase letters, digits, and hyphens. The v3 names `implement`, `review`, `consult`, and `other` are not valid agent names.
- Without `rules`, the agent gets every rule. `rules: []` gives the agent no rules. An unknown rule name makes the agent invalid.
- A rule file has no frontmatter. Its name is the file name without `.md`.
- An invalid rule file makes each agent that uses it invalid. An agent without `rules` uses every rule, so any invalid rule file makes that agent invalid.
- The agent text and its rules together must stay at or below 24,000 bytes. For Codex, the text after TOML escaping must also stay at or below 28,000 characters, so the command line fits on Windows.
- `fallback` is optional. It names one other agent whose profile route this agent uses when the profile does not map this agent. `submit` with `agent=A` and a fallback `F` checks `A` first and `F` second. The job keeps `agent=A` and the worker gets the text of `A`. If neither agent has a route, `submit` returns `agent_unrouted` and names both. A fallback does not chain: Refract follows one level only. The `list` agent entry and `wait` job carry `fallback` and `route_agent`.
- Do not put credentials in agent or rule text.

On every attempt, Refract adds the agent text and its rules after the default system prompt of the backend:

| Backend | Channel |
| --- | --- |
| `claude` | `--append-system-prompt-file` |
| `codex` | `-c developer_instructions=...` |
| `pi` | `--append-system-prompt` |
| `agy` | `--add-dir` with a folder that holds an `AGENTS.md` file |

The files for one attempt live in `<state>/runs/<job>/<seq>` and are removed when the attempt ends. An `agy` attempt instead uses `<state>/agy-sessions/<key>`, one folder for each worker session, and Refract keeps that folder, because a resumed Agy conversation runs commands in it. Refract writes nothing into a provider home such as `~/.claude` or `~/.codex`. A worker attempt writes nothing into the project checkout. The one exception is a config tool call with `scope=project`. It writes only `<repo>/.refract/config.toml` with its `config.toml.bak` and `config.toml.lock` files, and `<repo>/.refract/agents/*.md`.

`submit` checks the agent before it queues a job. An agent that no file defines returns `unknown_agent`. An invalid agent or rule file returns `config_invalid` with the file path. An agent that the profile does not map returns `agent_unrouted`. `refract doctor` lists every invalid file under `agent_issues`.

### Upgrading from 3.x

1. Set `schema_version = 4` in `~/.refract/config.toml` and in each `<repo>/.refract/config.toml`.
2. Rename the profile keys: `implement` to `worker-implement`, `review` to `code-review`, `consult` to `adviser`, and `other` to `general`. A config that still uses an old key or `schema_version = 1` fails with `config_invalid` and a hint that names these renames.
3. Delete `~/.refract/task_guide.json` and any `<repo>/.refract/task_guide.json`. Refract 4 ignores these files.
4. Update the plugin and the server together. A 3.x plugin calls `submit` with `workflow`, and Refract 4 rejects that call with `invalid_request`.

On the first start, the daemon migrates `refract.db` from schema 1 through to schema 5 in place, backing up each step to `refract.db.1.bak`, `refract.db.2.bak`, `refract.db.3.bak`, and `refract.db.4.bak`. Old jobs keep their history with the new agent names.

## MCP tools

The daemon serves MCP at `http://127.0.0.1:8765/mcp`. Eight self-describing MCP tools cover the job lifecycle and the config:

| Tool | Purpose |
| --- | --- |
| `submit` | Queue a job with an agent and a prompt, or pass `from_job` to copy a finished job. With `from_job`, set only `target`, `fresh`, and `reasoning`, and never combine `from_job` with `review_of`. Pass `reasoning` to override the profile or target reasoning level for every attempt. Pass `review_of` with 1 to 16 distinct terminal job IDs to exclude their attempted backend and model from a review job. |
| `wait` | Block until any of 1 to 16 listed `job_ids` finishes or asks a question; `timeout_s=0` reads a job at once |
| `cancel` | Stop a queued or running job; returns `cancel_status` |
| `answer` | Reply to a worker's pending question |
| `list` | Active and recent jobs, agents, and profiles for a project |
| `target`, `profile`, `agent` | List, get, add, edit, and delete targets, profiles, and agent files. See [Config tools](#config-tools) |

The same URL serves two protocol generations. Requests for protocol 2026-07-28 are stateless: there is no `initialize` call and no session. Clients from 2025 call `initialize` and receive an `Mcp-Session-Id` session. Those sessions do not expire while idle. Refract advertises no change notifications and no resource subscriptions, and `subscriptions/listen` is refused. For protocol 2026-07-28 only, `tools/list` carries a cache hint of 5 minutes with private scope. Responses to 2025-era clients carry no cache hint.

Jobs are admitted first in, first out, up to `max_jobs` across all projects. Several jobs in one project can run at once and edit the same checkout. Jobs that share a project, session, and agent run one at a time.

`wait` returns `{job, result, truncated, result_path, pending_question, failure_kind, error, next_target, model, duration_ms, tokens, attempts, steps}`; `steps` is the latest attempt's step list or null, `error` is the worker or server error text of a failed, cancelled, or interrupted job (redacted and cut to at most 2000 characters, and a cut error ends in `... [error text cut]`) and null otherwise, `job.reasoning` is the requested override, and each `attempts` entry carries `reasoning` (the effective level of that attempt). `list` returns `{active, recent, agents, profiles}`; each active row includes `steps` (`{done, total, current}` or null), terminal rows omit `steps`, and each agent has `name`, `description`, `source`, and `rules`. A response stays below 9,000 UTF-8 bytes. A longer result is truncated and carries `truncated: true` and `result_path`; read the full text from that file. `cancel` returns `{job, cancel_status}`, where `cancel_status` is `terminated` for a queued job, `requested` for a running job, and `already_terminal` for a finished job, which is never changed.

### MCP authentication

MCP bearer authentication is opt-in (`[daemon] mcp_auth = false` by default). When `mcp_auth = true`:

- On start, the daemon creates `~/.refract/mcp_token` once (`0600` on POSIX; inherited folder ACL on Windows) and reuses it across restarts.
- `~/.refract/daemon.json` gains an `mcp_token` key only while `mcp_auth = true`. Its `token` key stays fresh on every start for ownership and `/dashboard/api/shutdown`.
- Requests to `/mcp` must send `Authorization: Bearer <token>` (compared with `hmac.compare_digest`); missing or invalid headers return HTTP 401. When `mcp_auth = false`, the `Authorization` header is ignored.
- `/ask`, `/dashboard`, and `/dashboard/api/*` do not use the MCP bearer token. `refract status` still reports running when `/mcp` answers 401.

Host support when `mcp_auth = true`:

| Host | Behavior |
| --- | --- |
| Claude Code | `plugin/.mcp.json` sends `Authorization: Bearer ${REFRACT_TOKEN:-}`. Export `REFRACT_TOKEN="$(cat ~/.refract/mcp_token)"` before starting Claude Code. |
| Pi | `plugin/pi/extensions/refract.ts` reads `~/.refract/mcp_token` (or `REFRACT_TOKEN` if set) and passes the `Authorization` header to `registerMcpServer`. |
| Codex | `plugin/.codex-plugin/plugin.json` shares `plugin/.mcp.json`, and Codex does not expand `${REFRACT_TOKEN:-}`. Keep `mcp_auth = false` with the plugin `.mcp.json`, or configure a manual `[mcp_servers.refract]` entry with `bearer_token_env_var = "REFRACT_TOKEN"` in `~/.codex/config.toml` and export `REFRACT_TOKEN`. |
| Antigravity | `plugin/mcp_config.json` does not send auth headers. Keep `mcp_auth = false`. |

### Config tools

The `target`, `profile`, and `agent` tools read and change the config and the agent files. Each takes `path` (a directory in the repository), `action` (`list`, `get`, `add`, `edit`, or `delete`), and `scope` (`global` by default, or `project`).

| Tool | Changes | Main arguments |
| --- | --- | --- |
| `target` | `[[targets]]` in `~/.refract/config.toml` | `id`, `values` |
| `profile` | `[profiles.*]` | `id`, `extends`, `agents` |
| `agent` | `<scope>/agents/<name>.md` | `name`, `description`, `body` or `body_path`, `rules`, `fallback` |

- Each write uses a revision check, a lock, a `.bak` backup, and an atomic replace. Comments in the TOML file stay. A write that makes the config invalid returns `config_invalid` and changes nothing. A file that changed during the call returns `revision_conflict`.
- With `scope=project`, `target` accepts only `env` for a global target. `profile` and `agent` write the project file or the project agent file. These are the only writes that go into the project checkout: `<repo>/.refract/config.toml` with its `config.toml.bak` and `config.toml.lock` files, and `<repo>/.refract/agents/*.md`. A project path that a symbolic link sends outside `<repo>/.refract` returns `invalid_request` and writes nothing. The agent write lock lives under `~/.refract/locks`.
- A null value removes an optional key. `profile` `agents` accepts a target id, a list of target ids, or `{targets, timeout_s, reasoning, strategy}`, and `profile` responses include `reasoning` and `strategy` on each entry and route. `edit` on an agent keeps each field that the call does not pass. For `profile` and `agent`, an explicit null for `extends`, `rules`, or `fallback` removes the value.
- `delete` returns `in_use` while a profile selects the target, a profile extends or defaults to the profile, or a profile key or another agent's `fallback` names the agent. `add` on an existing id returns `already_exists`. A missing id returns `not_found`.
- `target` masks `env` values as `"***"` while keeping keys. On `edit`, passing `"***"` keeps the value stored in that file; `"***"` on `add` or for a key missing from the written file returns `invalid_request`. Keep credentials in the CLI login where possible. Never put a credential in `args`, agent text, or rule text.
- `agent` accepts the agent text as `body`, or as `body_path`. `body_path` must be an absolute path to a regular, non-symlink UTF-8 file of at most 24,000 bytes inside the temporary directory of the daemon. Pass one of the two.
- `agent` `get` returns the start of a long body with `body_truncated`. A list that does not fit the 9,000-byte limit returns `truncated` and `omitted`.
- The tools are not read-only and not idempotent. Their annotations say so.
- The tools need `tomlkit`, which is now a core dependency.

### Recovery and Routing

- `submit(from_job=X)` runs a finished job again. The source job must be terminal and not pruned. Without `target`, the new job pins the source job's stored `next_target` when that target is still in the profile. Otherwise it uses the target after the source job's last attempt in profile order; with none left, the error is `targets_unavailable`. `next_target` comes from the route order that the daemon computed at job start. `target`, `fresh`, and `reasoning` are the only other parameters. `fresh` defaults to null. Without `from_job`, null means false. With `from_job`, omitting `fresh` copies the source job's value, and an explicit `fresh=false` overrides a source job that used `fresh=true`. With `from_job`, an empty `reasoning` copies the source job's override; a non-empty value replaces it and is validated again against the resolved or pinned target.
- `submit(review_of=[...])` excludes each review target whose `backend` and `model` match any attempt, including failed attempts, of a listed job. For `agy`, Refract compares base model names with the trailing reasoning level suffix removed, so a review excludes every level variant of an attempted `agy` model. Other backends compare `(backend, model)` exactly; an empty `model` matches only another empty `model` on the same backend, and reasoning level does not matter. An empty list equals an omitted `review_of`. A non-empty list holds 1 to 16 distinct non-empty job IDs, or admission returns `invalid_request`. Passing `review_of` with `from_job` also returns `invalid_request`. A listed job may belong to any project, such as a wave worktree of the same repository. An unknown job returns `unknown_job`. A non-terminal listed job returns `invalid_state`. A listed job with no attempts excludes nothing. When every review target is excluded, admission returns `agent_unrouted` naming `review_of` and the excluded targets. `submit(from_job=X)` on a review job applies the stored `review_of` exclusion again against the current profile, and pinning an excluded `target` returns `invalid_request`.
- When an attempt is `replay_safe`, the server recovers inside the same job and records one `attempts` row per step. A failure that matches `retry.codes` or `retry.patterns` retries on the same target. `context_overflow` opens one fresh session. A `transient` or `target_fatal` failure falls back to the next eligible target. The `attempts.reason` values are `initial`, `retry`, `fresh_session`, `fallback`, and `resume`.
- An attempt is `replay_safe` only when the target streams events, no `tool.started` event occurred, and the worker asked no question. A failed attempt that is not `replay_safe` gets one silent resume for each job. The resume runs on the same target, continues the failed attempt's own backend session, and sends the fixed `RESUME_PROMPT`. It runs only when `failure_kind` is `transient`, the target streams events, the driver reported a session ID, the error is not `timeout` or `idle_timeout`, and the provider is not quota gated. A quota gated provider writes a `routing.resume_gated` log event and skips the resume. The resume is one `attempts` row with `reason` `resume`, and nothing follows it. Otherwise, or when the resume fails, the job ends with `failure_kind`, plus `next_target` when one remains. Inspect the checkout before calling `submit(from_job=...)`.
- An open circuit skips a target until its cooldown ends. When no target is available, the error is `targets_unavailable` with `retry_after_s`.
- Errors return `code`, `message`, and `next_action`. `invalid_request` means the arguments did not match the schema or named an unknown target.

### Restart policy

On daemon start, `running` jobs become `interrupted`, `open` questions become `expired`, and `queued` jobs resume. Refract never re-runs an interrupted job by itself. The Coordinator calls `submit(from_job=...)` to run it again. A blocked `wait` sees the new state on its next DB read.

On start, a database with `user_version` 1, 2, 3, or 4 is migrated in place to schema 5. Before each migration step, Refract copies the database, with its `-wal` and `-shm` files, to `refract.db.1.bak`, `refract.db.2.bak`, `refract.db.3.bak`, or `refract.db.4.bak`. A database with any other `user_version` besides 5 is retired: Refract copies it and its `-wal` and `-shm` files to `refract.db.<user_version>.bak`, removes the old files, and creates a new schema 5 database. Existing `.bak` files are never overwritten or deleted, and old job history from a retired database does not appear in the dashboard.

The full contract for Coordinator agents is in [`tool-contract.md`](../plugin/skills/coordinating-work/references/tool-contract.md).

## Worker questions

Each worker gets `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN` in its environment. Running `refract ask "<question>"` blocks until the Coordinator calls `answer` or `ask_timeout_s` passes. Running `refract update-steps` reads `{"steps":[{"title":str,"status":str}]}` as UTF-8 bytes from standard input and posts `{token, steps}` to `/steps` derived from `REFRACT_ASK_URL` (1 to 12 steps; status in `pending`, `in_progress`, `done`, `skipped`, `failed`; non-blank title up to 80 characters with no control characters). Unchanged step lists skip the database write and the `steps` hub event. A new attempt starts with no steps, `submit(from_job=...)` does not copy steps, and 7-day content pruning clears `steps`. The worker's tool shell must have `refract` on `PATH`.

`refract serve` removes `REFRACT_TOKEN` from its environment at startup, and target `env` rejects `REFRACT_TOKEN` alongside `REFRACT_ASK_*` keys, so workers do not inherit `REFRACT_TOKEN` through the process environment. Workers still run as the same local user and can read `~/.refract/daemon.json`.

## Dashboard

Open `http://127.0.0.1:8765/dashboard/` while the daemon runs. A sticky top bar switches between **Overview** (`/dashboard/`) and **Jobs** (`/dashboard/jobs` and `/dashboard/jobs/<id>`) and displays a `Live` or `Reconnecting` status indicator for the `GET /dashboard/api/events` stream. `/dashboard/` with a console filter parameter (`state`, `project`, `repo`, `agent`, `target`, `q`, or `cursor`) redirects to `/dashboard/jobs` with the same parameters, and unknown `/dashboard/...` paths redirect to `/dashboard/`. The former `/dashboard/insights`, `/dashboard/targets`, and `/dashboard/usage` paths are unknown paths, so they redirect to `/dashboard/` with the default range; the server still returns the app page for them. The Overview page is a Grafana-style page of 6 collapsible rows: Status, Jobs, Tokens, Failover, Targets, and Quotas. Each row remembers its open or closed state in browser `localStorage` under `refract.dashboard.row.<id>` and keeps it in memory when `localStorage` is unavailable. The time range picker sets `/dashboard/?days=<1|7|30|365>` (default `7`), and one stats query, sent with the browser's UTC offset, serves every stats panel. While a new range loads, and after a failed refresh, each panel keeps its last good data labeled with its real range (`Last 1 day` or `Last <N> days`), and a failed refresh shows `Refresh failed`. The Status row shows Health, Needs you, and Running link tiles (the Health tile links to `#targets`, or to `/dashboard/jobs?state=failed` when the configuration is not invalid and at least one job failed in the last 24 hours), the stat panels Success rate, Jobs finished, Worker hours, Cache hit ratio, and Failover saves, a Now running table with elapsed time, step progress, and server-clock-adjusted time left (flagging jobs at or below 20% of `timeout_s`), and a Needs attention list (pending questions, near-timeout jobs, and 24-hour failures). The Jobs row shows Jobs finished by state (stacked bars), Success rate by target (lines), Mean attempt duration by target (lines), and the jobs breakdown table. The Tokens row shows Tokens by model (stacked areas), Cache hit ratio by model (lines), and token tables by model, backend, and target; the token charts count tokens for each attempt, while the tables count tokens for each job under the model of its last attempt. The Failover row shows Attempts by reason (stacked bars) and the failover saves stat panels. The Targets row shows a Configuration health stat panel (including `latest_error` when invalid) and one attention-ordered table (`Target`, `Backend`, `Model`, `Health`, `Breaker`, `Active / Max`, `Cooldown (s)`, `Open until`, and `Probing`), and it polls `GET /dashboard/api/targets` every 15 seconds while Overview is open. The Quotas row shows one card for each provider, with each quota window as percent used and a Refresh button that fetches `GET /dashboard/api/quotas?refresh=1` and updates the header quota strip; both share one quota query that polls every 2 minutes, and the header quota strip shows each provider's 5h window as percent used. Each time-series panel has a legend table with Min, Max, Mean, Median, and Count, a screen-reader data table, and keyboard point navigation. The job list query runs only on console routes. The Jobs console fills the viewport below the navigation bar (`100dvh`) with no document scroll so only the job list panel and active detail tab content scroll independently, keeps a fixed job detail header (job ID, state badge, agent, target, actions, progress strip, and a collapsible `Steps done/total` checklist that starts collapsed) and fixed tab list, preserves transcript scroll position across tab switches while positioning `Jump to latest` inside the detail panel (other tabs reset to the top), groups loaded jobs by repository and worktree (main worktree first, active worktrees by newest job, removed worktrees last and collapsed with a `Removed` label, and `"N loaded"` counts), filters through a Repository select (with indented worktrees setting `repo` or `project`), State/Agent/Target selects, and a unified `Search` input (`q`), shows jobs with state badges, relative times, failure kinds, live transcripts (with Expand all and Collapse all), always-rendered Markdown for Prompt and Result, and an `Attempts` tab (`?tab=attempts`) displaying the failover chain and per-attempt metrics, and lets you cancel, retry, and answer jobs from job detail; retry calls `POST /dashboard/api/jobs` with `from_job`. Overview and console queries fall back to 30-second polling when the event stream is closed, and the stats query refreshes on `terminal` and `resync` server events after a 10-second trailing debounce. When a newer stable release is cached, a closable update banner below the navigation bar shows `Refract <version> is available. Run: refract update` on every view; it polls `GET /dashboard/api/update` every 5 minutes, stores the closed version in browser `localStorage` so it appears again only for a newer version, and hides for the current page session if `localStorage` is unavailable. Dashboard routes accept loopback clients only.

Read endpoints for the dashboard include:

- `GET /dashboard/api/overview`: live snapshot with UTC `now`, active `counts` (`running`, `queued`), `active` queued and running jobs (ordered by `created_at`, then `id`, with latest `attempt_seq`, `attempt_started_at`, `timeout_s`, `deadline_at`, `steps` summary, and `pending_question`), and `recent_failures` from the last 24 hours (`since`, full `count`, and the newest 10 failed `jobs`).
- `GET /dashboard/api/jobs`: paginated job summaries ordered by `created_at` descending, then `id` descending. Supports `state`, `project`, `repo` (mutually exclusive with `project`; unknown values return an empty page), `agent`, `target`, `q` (case-insensitive substring match across job ID, project root, state, agent, profile, target, and session; up to 200 characters), `cursor`, and `limit` (1 to 200). Each summary includes `repo_root`, `branch`, and `removed` (`null` until the background Git worktree map refreshes every 60 seconds or on an unmapped root). `options` includes `states`, `projects` (`{id, root}`), `repos` (`[{root, worktrees: [{project_id, root, branch, removed}]}]`), `agents`, and `targets`.
- `GET /dashboard/api/jobs/{job_id}`: job detail, including `attempts` in `seq` order using the same attempt format as MCP `wait`.
- `GET /dashboard/api/stats`: local usage analytics for 1, 7, 30, or 365 day windows; see [Stats](#stats).
- `GET /dashboard/api/targets`: target health, circuit breaker state, concurrency, cooldown, probing status, and daemon configuration health.
- `GET /dashboard/api/quotas`: live provider quota readings; see [Quotas](#quotas).
- `GET /dashboard/api/update`: cached update status as `{"update_available": boolean, "latest_version": "X.Y.Z" | null}` with `Cache-Control: no-store`. Makes no network call, compares the cached version in `${REFRACT_HOME:-~/.refract}/update-check.json` against the installed version, and returns `{"update_available": false, "latest_version": null}` when no newer stable version is cached or `REFRACT_NO_UPDATE_CHECK` is set to `1`, `true`, or `yes` in any letter case.

## Quotas

`GET /dashboard/api/quotas` reads live provider quotas from local CLI logins and returns HTTP 200 with `probing` and `providers` in the order `claude`, `codex`, `antigravity`. Pass `?refresh=1` to bypass the 120-second cache; each provider is still probed at most once every 10 seconds, and other `refresh` values are ignored. The route accepts loopback clients only.

Probes run when the route is requested and when a job starts and a cached reading is older than 120 seconds, with no background polling. Routing reads these readings to decide which provider is gated; see [Route strategy](#route-strategy). Each provider's reading (including errors) is cached in memory for 120 seconds behind a per-provider lock (with a 10-second minimum interval for `?refresh=1`). A failed probe after a good reading keeps the last good windows with `stale: true` and their `fetched_at`. Refract reads Claude and Codex credential files only during a probe, keeps no copy, never refreshes tokens, never writes credential files, and never reads the macOS Keychain. For Antigravity, Refract does not read credential files itself; it runs `agy usage --json`, which uses its own login and writes its own log file.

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
| Tokens | Overall `total` plus groupings `by_backend`, `by_model`, and `by_target`: input, uncached input, output, cache read, cache write, job count, and cache hit ratio (`cache_read / (uncached_input + cache_read)`). |

Uncached input is `max(0, input - cache components)`, where the components are those that the backend already counts in `input`. These are `cache_read` for `codex`, and `cache_read` plus `cache_write` for `claude` and `pi`. For `agy` and an empty backend, Refract subtracts nothing. A job that ended before target selection appears as `unassigned`.

### Series

The response adds two top-level fields: `bucket_s`, the bucket size in seconds, and `series`, a list of buckets in ascending `start_s` (UTC epoch seconds). Each bucket has 5 maps. A bucket with no data has 5 empty maps. The existing fields keep their names and values.

| Map | Bucket time | Key | Value |
| --- | --- | --- | --- |
| `jobs_finished_by_state` | `COALESCE(jobs.finished_at, jobs.updated_at)` | Terminal state: `succeeded`, `failed`, `cancelled`, or `interrupted` | Job count |
| `success_rate_by_target` | `COALESCE(jobs.finished_at, jobs.updated_at)` | Target of the last attempt, or `unknown` | `succeeded / (succeeded + failed)`. A target with no succeeded or failed job is absent. |
| `mean_attempt_duration_ms_by_target` | `attempts.finished_at` | Target of the attempt | Mean of non-null `duration_ms`. Zero counts. Null does not count. |
| `tokens_by_model` | `attempts.finished_at` | Model of the attempt with the provider prefix removed, or `unassigned` | `total` and `cache_hit_ratio` (see below) |
| `attempts_by_reason` | `attempts.started_at` | `initial`, `retry`, `fresh_session`, or `fallback` | Attempt count, running attempts included |

Token charts credit tokens to the attempt that used them, not to the job. For each model, `total` is uncached input plus cache read plus cache write plus output. `cache_hit_ratio` is `cache_read / (uncached_input + cache_read)`, or `null` when the denominator is zero. Uncached input follows the per-backend rule above, applied to each attempt. An attempt with no token counts does not count. The token tables credit each job to the model of its last attempt, so a failed-over job can show different totals in a chart and in a table.

`bucket_s` depends on the window. A bucket edge is `floor((utc_epoch_s + offset_s) / bucket_s) * bucket_s - offset_s`, where `offset_s = tz_offset_minutes * 60`. Refract does not round an offset to whole hours. The series covers the window `[start, end)`: the first bucket contains `start`, the last bucket is the last one that starts before `end`, and each bucket counts only events inside the window. The first and last buckets can cover only part of their span.

| Window | `bucket_s` | Bucket count | Bucket count when `end` is on an edge |
| --- | --- | --- | --- |
| 1 day | 3600 | 25 | 24 |
| 7 days | 21600 | 29 | 28 |
| 30 days | 86400 | 31 | 30 |
| 365 days | 86400 | 366 | 365 |

`refract stats` prints the job count, worker hours, success rate, failover saves, and model count. Use `--json` for every field, including `bucket_s` and `series`. The terminal UI and the text output read only the earlier fields.

### Database schema 5

The database uses `PRAGMA user_version=5`, which adds `resume` to the values that `attempts.reason` accepts; schema 4 added `attempts.reasoning`. On start, a schema 1 database is backed up to `refract.db.1.bak` and migrated to schema 2, a schema 2 database is backed up to `refract.db.2.bak` and migrated to schema 3, a schema 3 database is backed up to `refract.db.3.bak` and migrated to schema 4, and a schema 4 database is backed up to `refract.db.4.bak` and migrated to schema 5. Each step runs in one transaction and copies the `-wal` and `-shm` files with the backup. A database with any other `user_version` is retired to `refract.db.<user_version>.bak`, with its `-wal` and `-shm` files, and replaced with a new schema 5 database; see [Restart policy](#restart-policy).

## Telegram mini app

`refract telegram` runs a separate loopback gateway and alert worker for one Telegram user. It serves a read-only Telegram mini app under `/miniapp/` and sends bot alerts for failed jobs and worker questions.

The mini app has four screens:

- **Overview**: running, queued, question, and 24-hour failure counts; pending questions and recent failures that need attention; and running workers with progress steps and the last 3 output lines from `/live`.
- **Jobs**: paginated job list with state filters and a read-only job detail view showing the prompt, result, error, pending question text, steps, and attempts. It has no full transcript and no cancel, retry, or answer actions.
- **Usage**: local usage stats across 1, 7, 30, or 365 days and read-only provider quotas.
- **Targets**: target health and daemon configuration health.

The alert worker watches the daemon event stream and sends a Telegram message when a job finishes as `failed` after gateway start or when a running worker asks a new question. Each alert includes an **Open job** button that opens `<public_url>/miniapp/jobs/<job_id>`.

### Setup

Refract does not set up or manage the HTTPS tunnel. Run your own tunnel in front of the local gateway.

1. Create a bot with `@BotFather` in Telegram and save its bot token.
2. Open a chat with your bot in Telegram and press **Start** one time. Without this step, Telegram rejects bot messages with HTTP 403 and the gateway drops alerts.
3. Find your numeric Telegram user ID (a positive integer).
4. Add `[telegram]` to your global config file (`~/.refract/config.toml` by default, or `$REFRACT_HOME/config.toml` when `REFRACT_HOME` is set):

   ```toml
   [telegram]
   user_id = 123456789
   public_url = "https://example.com"
   port = 8766
   host = "127.0.0.1"
   ```

5. Export `REFRACT_TELEGRAM_BOT_TOKEN` only in the shell that runs `refract telegram`. Start `refract serve` from a shell without `REFRACT_TELEGRAM_BOT_TOKEN` so workers do not inherit it.
6. Run your own HTTPS tunnel to `<host>:<port>`, which is `127.0.0.1:<port>` by default (for example Cloudflare Tunnel, ngrok, or Tailscale Funnel) and set its HTTPS URL as `public_url`. The tunnel must keep the public `Host` header (including any non-default HTTPS port) and forward both `/miniapp/` and `/dashboard/api/` to the gateway. A rewritten `Host` header gets HTTP 403, and a tunnel that forwards only `/miniapp/` loads the page with no data.
7. Run `refract telegram`. It has no `--host` option. It binds the `[telegram] host` address (default `127.0.0.1`) on `port`. At startup it calls `setChatMenuButton` to link the mini app (and continues with a warning if that call fails), then starts the alert worker and HTTP gateway. It exits with code 1 when `REFRACT_TELEGRAM_BOT_TOKEN` is missing or empty, the config fails to load, `[telegram]` is missing, or the port is already in use.

### Security

- The Refract daemon stays loopback-only and keeps its existing CSRF and origin checks.
- The gateway binds `[telegram] host` (default `127.0.0.1`) on `port`. For each request, it runs the `Host` check first, then on `/dashboard/api/*` the rate-limit and API authentication checks, and then the `GET`-only method check.
- A non-loopback `host`, such as `0.0.0.0`, lets other machines reach the gateway directly. `refract telegram` then logs the warning event `telegram.cli.non_loopback_host`. The same `Host`, rate-limit, `X-Telegram-Init-Data`, and `GET`-only checks apply. `/miniapp/` static files need no `X-Telegram-Init-Data`. Keep the default `127.0.0.1` unless your reverse proxy or tunnel runs on another machine or in a container.
- Every request must send a single `Host` header that matches `public_url` (otherwise HTTP 403).
- API routes share a global rate limit of 120 requests per 60 seconds across all clients (HTTP 429 when exceeded).
- Every API request must send a single `X-Telegram-Init-Data` header with a valid HMAC-SHA256 signature no older than 3600 seconds and no more than 60 seconds in the future (otherwise HTTP 401), from the configured `user_id` (otherwise HTTP 403).
- Only `GET` requests are allowed. A non-`GET` request returns HTTP 405 only after it passes the earlier `Host`, rate-limit, and API authentication checks.
- The gateway exposes only read-only typed endpoints: `GET /dashboard/api/overview`, `/live`, `/jobs` (`state`, `cursor`, `limit`), `/jobs/{job_id}`, `/stats` (`days`, `tz_offset_minutes`), `/quotas` (never forwards `refresh`), and `/targets`. It drops unknown fields and browser headers, sends no CORS headers, sets `X-Content-Type-Options: nosniff` and `Cache-Control: no-store` (`no-cache` for `/miniapp/` HTML), and returns fixed error messages. Common responses include HTTP 400, 401, 403, 404, 405, 429, 502, and 503 when the daemon is unavailable.
- The gateway reads only the daemon host and port from `daemon.json`. It never reads the daemon token and never logs the bot token or Bot API URL.

### Data exposure

The Jobs detail screen shows full prompts, results, errors, and worker question text. Your HTTPS tunnel provider ends TLS and can read this data in transit. Bot alerts contain metadata only: job ID, state, agent, target, failure kind (for failures), repository folder name, and the **Open job** button link. If Refract jobs can contain sensitive personal data, get approval before you use the mini app.

### Known limits

- Alerts are not sent for events that happen while `refract telegram` is stopped. There is no catch-up for earlier failures or questions.
- A worker question asked during the gateway's startup scan gets no alert.
- The alert worker caps its recent-alert dedupe cache at 10,000 keys in memory and evicts the oldest keys first. Alerts that were dropped after bot or network errors (including HTTP 403) also occupy this cache. Pending questions seen during the startup scan are held in a separate startup-question set outside this cache until they clear on a later rescan. After more than 10,000 handled alerts in one gateway run, a rescan can resend older alerts.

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
| `REFRACT_QUOTA_PROBE` | Set to `0` to disable dashboard quota probes on `GET /dashboard/api/quotas` |
| `REFRACT_TELEGRAM_BOT_TOKEN` | Telegram Bot API token for `refract telegram`; export only in the gateway shell so daemon workers do not inherit it |

## Development

```bash
uv sync --all-extras
uv run pytest
```

Tests that call real worker CLIs are marked `live` and skipped by default. Run them with `uv run pytest -m live`.

The dashboard source is in [`web/`](web). `pnpm run build` writes the bundle to `src/refract/dashboard_static/app`, which is committed.
