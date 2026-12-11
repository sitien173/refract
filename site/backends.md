---
layout: default
title: Backends
nav_order: 6
---

# Backends

Refract accepts exactly four `backend` values: `agy`, `codex`, `pi`, and `claude`. The daemon resolves each through `PATH`.

The `coding_agent_cli` library builds each backend command line, runs the process, and parses its output. It launches argv directly with `shell=False`. On Windows, it resolves npm `.cmd` launchers through their matching PowerShell shim with `-NonInteractive`. Values in target `args` are individual argv tokens, not a shell command and not a shell-quoted string.

## Target fields

`id` and `backend` are required. Optional: `model`, `backend_profile`, `reasoning`, `system_prompt`, `args`, `max_concurrency`, `retry` (a policy without `codes` or `patterns` retries nothing), `env`. Credentials stay in each CLI's own store or in the target `env` table, never in `args`: target settings other than `env` are snapshotted into job records.

## Profile fields

A profile maps agent names such as `impl`, `review`, `advise`, and `general` to a target id, an ordered list of ids, or a table with `targets`, `timeout_s`, `reasoning`, `strategy`, and `weights`. Later ids in a list are fallbacks. `extends` inherits another profile. An agent that no profile in the chain maps fails with `agent_unrouted`. `[daemon].default_profile` must name a declared profile.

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

The `[daemon]` key `quota_threshold_percent` sets the quota gate threshold.

See [Configuration]({% link configuration.md %}) for the full key tables.

## Backend summary

| `backend` | Detect | List models | `reasoning` becomes |
| --- | --- | --- | --- |
| `agy` | `command -v agy` | `agy models` | rewrites `--model` to the matching `agy models` catalog variant (never `--effort`) |
| `codex` | `command -v codex` | no listing command; ask the user, or omit `model` to use the Codex default | `-c model_reasoning_effort=<value>` |
| `pi` | `command -v pi` | `pi --list-models` | `--thinking <value>` |
| `claude` | `command -v claude` | aliases such as `opus`, `sonnet`; see `claude --help` | `--effort <value>` |

Valid `reasoning` values belong to each CLI; confirm them in its `--help` before writing them.

- `system_prompt` is passed to `pi` and `claude`.
- To isolate a `pi` worker from context files, extensions, skills, and prompt templates, set `args = ["--no-context-files", "--no-extensions", "--no-skills", "--no-prompt-templates"]`. Add `"--tools", "read,grep,find,ls"` to limit it to read and search tools.
- To isolate a `claude` worker from CLAUDE.md, plugins, hooks, and MCP servers, set `args = ["--safe-mode", "--strict-mcp-config"]`. Add `"--tools", "Read,Grep,Glob"` to limit it to read and search tools.

## Permission flags

The `coding_agent_cli` library builds each worker's argv and does not add permission flags. Refract adds them so that workers run without prompts.

| `backend` | Refract adds | Position |
| --- | --- | --- |
| `codex` | `--yolo` | Before target `args` |
| `claude` | `--permission-mode bypassPermissions` | Before target `args` |
| `agy` | `--dangerously-skip-permissions` | Before target `args` |
| `pi` | `--approve` | After target `args`, so a target cannot disable it |

## Target arguments

Every target accepts an `args` array for backend-specific options that do not have a first-class target field:

```toml
[[targets]]
id = "codex-audit"
backend = "codex"
model = "gpt-5.5"
reasoning = "high"
args = ["--color", "never", "-c", "web_search=live"]

[[targets]]
id = "agy-planner"
backend = "agy"
args = ["--mode", "plan", "--sandbox", "--print-timeout", "10m"]

[[targets]]
id = "pi-offline"
backend = "pi"
model = "openai/gpt-5"
args = ["--provider", "openai", "--offline"]
```

Keep one option or value per TOML array item. Repeat both items for repeatable options, for example `args = ["--add-dir", "D:/one", "--add-dir", "D:/two"]`. Do not put API keys or other credentials in `args`: target configuration is snapshotted into job records. Use each CLI's credential store or the target `env` table instead; `env` values are never stored in job records.

The library owns the non-interactive transport, the workspace, the prompt, output parsing, and the session argument. Refract adds only the permission flags and the target `args`. For Claude Code and Pi, Refract passes `model`, the effective `reasoning` (from `submit`, the profile agent entry, or `target.reasoning`), and `system_prompt` as request fields, and the library turns them into CLI arguments. For Agy, Refract passes only `model` to the library; when an effective reasoning level is set, Refract validates it and rewrites `model` to the matching `agy models` catalog variant before calling the library and never sends `--effort`. For Codex, Refract translates `model`, the effective `reasoning`, and `backend_profile` itself, so the library receives no Codex target fields. The library returns an error when `args` sets a flag it owns, for example `--output-format`, or sets a flag for a field the target already gives, for example `--model` with `model`. Refract maps each library outcome to retry and the circuit breaker. Avoid duplicating target fields or transport options in `args`; target arguments should be options only because the library supplies the prompt. Refract rejects the reserved end-of-options token `--`, NUL bytes, and, for Codex, `--cd`, `-C`, and their attached-value forms, so a target cannot leave its isolated worktree. Options such as Codex `--ephemeral` and Pi `--no-session` disable persistence and therefore prevent resuming that backend context on a later job. Refract applies these checks when loading TOML and when a target is constructed programmatically.

Flags were last checked on 2026-10-26 against the versions below. The `agy` flags were checked again against 1.5.26 on 2026-12-08:

- Antigravity CLI (`agy`) 1.5.26
- Codex CLI (`codex-cli`) 0.160.1
- Pi coding agent (`pi`) 1.4.0
- Claude Code (`claude`) 2.1.296

CLI flags can change between releases. Re-run `agy --help`, `codex exec --help`, `codex exec resume --help`, `pi --help`, and `claude --help` after upgrading a backend.

## Antigravity (`agy --print`)

Available flags:

| Flag | Value / purpose |
|---|---|
| `--add-dir` | Additional workspace directory; repeatable |
| `--agent` | Agent for this CLI session |
| `-c`, `--continue` | Continue the most recent conversation |
| `--conversation`, `-r`, `--resume` | Resume a conversation ID; library-owned |
| `--dangerously-skip-permissions` | Auto-approve tool permission requests; Refract-owned |
| `--disable-slash-commands` | Disable slash command and skill expansion in print mode |
| `--effort` | Effort level `low`, `medium`, `high`, `xhigh`, or `max` for compatible base model IDs; not used by Refract (see below) |
| `-i`, `--prompt-interactive` | Initial prompt followed by an interactive session |
| `--input-format` | `text` or `stream-json`; library-owned |
| `--json-schema` | JSON schema string or schema file path for structured output |
| `--log-file` | Override internal log path; library-owned |
| `--mode` | `accept-edits`, `auto`, or `plan` |
| `--model` | Session model |
| `--new-project` | Create a project for this session |
| `--output-format` | `text`, `json`, or `stream-json`; library-owned |
| `-p`, `--print`, `--prompt` | One-shot non-interactive prompt |
| `--print-timeout` | Print-mode time limit; default `0s` waits until the turn completes |
| `--project` | Project ID or project name |
| `--remote-agent` | Run conversations on remote agents |
| `--remote-control` | Create a remote connection at startup |
| `--sandbox` | Enable terminal restrictions |
| `--settings` | Session-only settings as inline JSON or a file path; never saved |

`acp`, `agent`, `agents`, `changelog`, `conversations`, `help`, `install`, `mcp`, `mic-serve`, `models`, `plugin`, `plugins`, `remote-control`, `update`, and `usage` are subcommands, not execution options.

The library owns `--print`, the prompt, `--conversation`, `--log-file`, `--output-format`, and `--input-format`. Refract adds `--dangerously-skip-permissions` for non-interactive execution. New sessions (no stored conversation ID) are created with `--new-project`, so agy registers the working directory as a project and loads its project context files from the first job. Everything else uses the Agy CLI default unless selected by target fields or `args`. The target `model` field is translated to `--model`; configure `--add-dir` or sandbox behavior explicitly when required. Agy `system_prompt` is ignored. Refract never sends `--effort` to `agy`; live `agy` 1.5.26 checks showed `--effort` works only with base model IDs and fails with level IDs and display names. Instead, when an effective `reasoning` level is set (from `submit`, the profile agent entry, or `target.reasoning`), Refract validates it against `low`, `medium`, `high`, and `xhigh` and rewrites `--model` to the matching variant from the `agy models` catalog (30 s timeout, 1-hour cache) while keeping the target's name form; see the Antigravity section of [`server/CLI_ARGUMENTS.md`](https://github.com/sitien173/refract/blob/main/server/CLI_ARGUMENTS.md) for the live checks, cache rules, and errors.

## Codex (`codex exec`)

Available `exec` options:

| Flag | Value / purpose |
|---|---|
| `-c`, `--config` | TOML `key=value` override; dotted keys and repeats supported |
| `--enable`, `--disable` | Repeatable feature toggle |
| `--strict-config` | Fail on unknown configuration fields |
| `-i`, `--image` | Initial image(s) |
| `-m`, `--model` | Model |
| `--oss` | Use an open-source provider |
| `--local-provider` | `lmstudio` or `ollama` |
| `-p`, `--profile` | Layer a named Codex configuration profile |
| `-s`, `--sandbox` | `read-only`, `workspace-write`, or `danger-full-access` |
| `--dangerously-bypass-approvals-and-sandbox` | Disable approvals and sandboxing |
| `--yolo` | Non-interactive approval/bypass mode; Refract-owned |
| `--dangerously-bypass-hook-trust` | Bypass hook trust |
| `-C`, `--cd` | Working root |
| `--add-dir` | Additional writable directory |
| `--skip-git-repo-check` | Permit a non-Git working root |
| `--ephemeral` | Do not persist session files |
| `--ignore-user-config` | Ignore `config.toml` (authentication still loads) |
| `--ignore-rules` | Ignore user/project exec-policy rules |
| `--output-schema` | JSON Schema for the final response |
| `--color` | `always`, `never`, or `auto` |
| `--json` | Emit JSONL events |
| `-o`, `--output-last-message` | Write the final agent reply to a file |

`codex exec resume` additionally accepts `--last` and `--all`; its documented subset also includes config/feature flags, image, model, bypass flags, skip-check, ephemeral, ignore-config/rules, output schema, JSON, and final message output. Refract supplies a specific session ID and does not use `--last`.

The library owns `exec`, `--json`, `--output-last-message`, the resume subcommand and session ID, the prompt, and the working directory, which it sets on the process. Refract adds `--yolo` for non-interactive execution. Everything else uses the Codex CLI default unless selected by target fields or `args`. Refract translates `backend_profile`, `model`, and `reasoning` to `--profile`, `--model`, `-c model="<model>"` when a profile is set, and `-c model_reasoning_effort="<reasoning>"`, and places them after target `args` so they win over a conflicting `-c` entry. Codex `system_prompt` is ignored. Arbitrary Codex configuration is available through repeated `-c` entries in `args`.

## Pi (`pi --mode json`)

Available execution options:

| Group | Flags |
|---|---|
| Model | `--provider`, `--model`, `--api-key`, `--thinking`, `--models`, `--list-models` |
| Prompt | `--system-prompt`, repeatable `--append-system-prompt` |
| Output | `--mode` (`text`, `json`, `rpc`), `-p`/`--print`, `--verbose` |
| Session | `-c`/`--continue`, `-r`/`--resume`, `--session`, `--session-id`, `--fork`, `--session-dir`, `--no-session`, `-n`/`--name` |
| Tools | `--no-tools`, `--no-builtin-tools`, `-t`/`--tools`, `--exclude-tools` |
| Resources | repeatable `-e`/`--extension`, `--skill`, `--prompt-template`; `--theme`; and their `--no-*` discovery switches |
| Context/trust | `--no-context-files`, `-a`/`--approve`, `-na`/`--no-approve` |
| Network | `--offline` |
| Export | `--export` |

The built-in tool names are `read`, `bash`, `edit`, `write`, `grep`, `find`, and `ls`. Pi also supports `@file` message arguments, but target `args` should contain options only because the library supplies the prompt.

The library owns `--mode json`, the prompt, and `--session`. Refract appends `--approve` after target arguments so it cannot be overridden. To isolate a target, add `--no-context-files`, `--no-extensions`, `--no-skills`, and `--no-prompt-templates` to `args`. To limit it to read and search tools, add `--tools read,grep,find,ls`. `system_prompt`, `model`, and `reasoning` become `--system-prompt`, `--model`, and `--thinking` respectively.

## Claude Code (`claude -p`)

Available execution options:

| Group | Flags |
|---|---|
| Model | `--model`, `--fallback-model`, `--effort`, `--betas`, `--max-budget-usd` |
| Prompt | `--system-prompt`, `--append-system-prompt` |
| Output | `-p`/`--print`, `--output-format` (`text`, `json`, `stream-json`), `--input-format`, `--json-schema`, `--include-partial-messages`, `--verbose` |
| Session | `-r`/`--resume`, `-c`/`--continue`, `--session-id`, `--fork-session`, `--no-session-persistence`, `-n`/`--name`, `--from-pr` |
| Tools | `--tools`, `--allowed-tools`, `--disallowed-tools`, `--permission-mode`, `--dangerously-skip-permissions` |
| Resources | `--add-dir`, `--agent`, `--agents`, `--plugin-dir`, `--plugin-url`, `--mcp-config`, `--strict-mcp-config`, `--settings`, `--setting-sources`, `--file` |
| Isolation | `--safe-mode`, `--bare`, `--disable-slash-commands` |
| Execution model | `--bg`/`--background`, `-w`/`--worktree`, `--tmux`, `--ide`, `--chrome` |

`agents`, `auth`, `doctor`, `mcp`, `plugin`, `project`, `install`, `update`, and `ultrareview` are subcommands, not execution options.

`--permission-mode` accepts `acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk`, and `plan`. `--effort` accepts `low`, `medium`, `high`, `xhigh`, and `max`.

Claude Code has no working-root flag. The workspace comes from the subprocess working directory, which Refract sets.

The library owns `-p`, `--output-format`, `--include-partial-messages`, `--resume`, and the prompt. Refract adds `--permission-mode bypassPermissions` for non-interactive execution, ahead of target arguments. A target cannot replace a library-owned flag: the library rejects it as `invalid_args`. The compiled argv is:

```
claude -p --output-format stream-json --include-partial-messages \
       [--resume <session-id>] [--model, --effort, --system-prompt] \
       --permission-mode bypassPermissions [target args]
```

The library sends the prompt on standard input, so a prompt that begins with `-` cannot be read as a flag value.

Target field translation:

| Field | Emitted argv |
|---|---|
| `system_prompt` | `--system-prompt <value>` |
| `model` | `--model <value>` |
| `reasoning` | `--effort <value>` |

`--safe-mode` disables CLAUDE.md, skills, plugins, hooks, MCP servers, custom commands, custom agents, output styles, workflows, custom themes, and keybindings. Authentication, model selection, built-in tools, and permissions continue to work normally, and admin-managed policy settings still apply. That combination is what makes it the usable analogue to Pi isolation. To isolate a target, add `--safe-mode` and `--strict-mcp-config` to `args`. To limit it to read and search tools, add `--tools Read,Grep,Glob`.

`backend_profile` has no Claude Code equivalent and is ignored.

Unsupported target arguments, documented rather than rejected in code, matching the existing treatment of Codex `--ephemeral` and Pi `--no-session`:

| Argument | Reason |
|---|---|
| `--no-session-persistence` | Sessions are never written to disk, so Refract cannot resume the context on a later job. |
| `--fork-session` | Resuming allocates a new session ID instead of reusing the original, breaking durable session continuity. |
| `--bg`, `--background` | Returns immediately as a background agent, so there is no result to capture. |
| `-w`, `--worktree` | Creates its own git worktree, which conflicts with the workspace Refract assigns. |
| `--bare` | Restricts Anthropic authentication to `ANTHROPIC_API_KEY` or `apiKeyHelper` and never reads OAuth or the keychain, so subscription logins fail. Use `--safe-mode` for isolation instead. |

`validate_target_args` adds no Claude-specific rule. The reserved `--` token and the NUL byte check already apply to every backend. Claude Code has no workspace-root flag to escape, so `--add-dir` is permitted for the same reason Codex `--add-dir` is permitted.

## Worker telemetry and context measurement capabilities

Each job stores six nullable token counters. Values a backend does not report remain null.

| Counter | Meaning | Codex | Claude Code | Pi | Agy |
|---|---|---|---|---|---|
| `context_window` | Context capacity limit | Rollout `model_context_window` | Observed in `modelUsage` | Unavailable null | Not reported, stays null |
| `context_used` | Current occupied context | Rollout `last_token_usage` | Derived response usage | Derived response usage | Derived step usage |
| `input` | Normalized input tokens | `turn.completed.usage` | Response and result | Message and summary | Step and result |
| `output` | Normalized output tokens | `turn.completed.usage` | Response and result | Message and summary | Step and result |
| `cache_read` | Cached input read tokens | `turn.completed.usage` | Response and result | Message and summary | Step and result |
| `cache_write` | Cache write tokens | `turn.completed.usage` | Response and result | Message and summary | Step and result |

### Backend notes

- **Codex:** `context_used` and `context_window` come from the last `token_count` entry in the session rollout file when present; otherwise both stay null. The `input` counter is a total over every model request in the job, so Refract does not use it as context occupancy.
- **Claude Code:** Capacity comes from `modelUsage.contextWindow` when the model matches; otherwise it stays null.
- **Pi:** Capacity is not reported and stays null.
- **Antigravity:** `context_used` is derived from the latest completed `step_update` usage (`input_tokens + cache_read_tokens + output_tokens`), and stays null if only the final cumulative `result` reports usage. `context_window` is not reported and stays null.

### Semantics, cache accounting, and observation timing

- **Flat counters:** `wait` returns the six counters under `result.tokens`. There is no measurement source, quality or timestamp. Active context occupancy stays separate from cumulative consumption.
- **Cache accounting:** `cache_read` and `cache_write` isolate cache contributions. For Codex, cumulative turn usage is summed across attempts; for Claude Code, response and result usage maps cached read and write tokens.
- **Observation and presentation timing:** Backends send `telemetry.updated` events with the known counters during a run. The final counters are stored in the job's `tok_*` columns when it finishes.
- **Unknown values:** A counter no attempt reported stays null. Missing counts are never filled with zero.

Source: [server/CLI_ARGUMENTS.md](https://github.com/sitien173/refract/blob/main/server/CLI_ARGUMENTS.md), [plugin/setup/backends.md](https://github.com/sitien173/refract/blob/main/plugin/setup/backends.md)
