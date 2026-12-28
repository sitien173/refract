# Non-interactive backend CLI arguments

Refract 5.0.10 · [Repository](https://github.com/sitien173/refract)

Flags were last checked on 2026-10-26 against the versions below. The `agy`
flags were checked again against 1.5.26 on 2026-12-08:

- Antigravity CLI (`agy`) 1.5.26
- Codex CLI (`codex-cli`) 0.160.1
- Pi coding agent (`pi`) 1.4.0
- Claude Code (`claude`) 2.1.296

CLI flags can change between releases. Re-run `agy --help`, `codex exec --help`,
`codex exec resume --help`, `pi --help`, and `claude --help` after upgrading a
backend.

The `coding_agent_cli` library builds each backend command line, runs the
process, and parses its output. It launches argv directly with `shell=False`.
On Windows, it resolves npm `.cmd` launchers through their matching PowerShell
shim with `-NonInteractive`. Values in target `args` are individual argv
tokens, not a shell command and not a shell-quoted string. Refract adds the
permission flags and the target options, then maps each library outcome to
retry and the circuit breaker.

## Daemon configuration

`~/.refract/config.toml` is required. It must contain non-empty `targets` and
`profiles` sections. `[daemon].default_profile` is also required and must name
one configured profile. Refract does not fabricate configuration entries.

`[daemon].host` defaults to `127.0.0.1`. `refract serve` accepts a host that is not
loopback, from `--host` or `[daemon].host`, only when `[daemon].remote_access` is
`true` (default `false`). Otherwise it exits with status 2. There is no
`--allow-remote` flag. With `remote_access = true`, a client that is not loopback
needs a login with `~/.refract/mcp_token` for the dashboard and a bearer token for
`/mcp`. Worker routes stay loopback-only. See the Remote access section of
`server/README.md`.

`REFRACT_HOME` overrides the state directory; otherwise it defaults to
`~/.refract`. `REFRACT_LOG_LEVEL`, `REFRACT_LOG_FILE`, `REFRACT_LOG_MAX_BYTES`,
and `REFRACT_LOG_BACKUP_COUNT` override logging settings. Relative log paths
resolve under the state directory. Logs are text in a private rotating file;
when file logging is disabled or fails, they go to stderr.

Profiles may declare one explicit parent with `extends`. A profile can map only
some agents. `submit` fails with `agent_unrouted` when the profile chain does
not map the agent.

```toml
[profiles.base]
worker = "codex-audit"

[profiles.advise-only]
extends = "base"
advise = "pi-offline"
```

## Job event monitor

`refract watch [--path DIR]` watches the project containing `DIR`, or the
current directory when `--path` is omitted. Inside Git, the project is the
repository root; outside Git, it is the directory itself. It prints a line for
each new job terminal state or pending question, with the job ID, agent, state,
and a `wait(job_ids=[...], timeout_s=0)` instruction. It also prints one
`board <slug> post <id> phase <N> from <author> mentions coordinator: <head>`
line for each new board post that mentions `role:coordinator`. It does not print the prompt,
result, or token. It reads daemon connection information from `daemon.json` in
`REFRACT_HOME` and reconnects after a daemon restart. It exits silently with
status 0 when `REFRACT_DISABLE` or `REFRACT_JOB_ID` is set, or when the path
is a file or does not exist.

The Claude Code plugin starts this monitor in interactive sessions when
`refract` is on PATH. Plugin monitors do not run with `-p`.

## Session reply channel

`refract channel` runs the plugin's stdio MCP channel server. It uses
`CLAUDE_PLUGIN_OPTION_RELAY_MODE` and `CLAUDE_CODE_SESSION_ID`. It stays idle
unless the mode is `channel` and the session ID is present. See the
[session channel setup](README.md#channel-research-preview).

## Worker coordinator questions

During a worker job, run `refract ask [--job ID] "<question>"` for an
unresolved decision. Without `--job`, the command reads `REFRACT_ASK_URL` and
`REFRACT_ASK_TOKEN` from the injected environment without daemon configuration.
Never print these values or copy them into prompts. For `--job`, see
[Host job option](#host-job-option).

The command blocks until the coordinator answers or the server ask timeout
expires, then prints the answer. The timeout response is exactly:

```text
No answer from coordinator; use your best judgment or end with BLOCKED.
```

Missing environment, connection failures, and HTTP rejection return nonzero.
If the command fails or shell tools are unavailable, return `BLOCKED` with
the unresolved question. The coordinator answers `result.pending_question`
through `answer`, then resumes `wait` on the same job ID.

The worker tool-shell PATH must contain the installed `refract` executable.
Targets whose tools exclude shell execution, such as Claude Code and Pi
targets with `--tools` limited to read and search tools, cannot run
`refract ask` and return `BLOCKED` instead.

## Worker plan board

During a worker job bound to a board phase, `refract board` reads and posts on
the plan board. Without `--job`, it reads `REFRACT_ASK_URL` and
`REFRACT_ASK_TOKEN` from the injected environment. The token binds each request
to the job. Never print these values or copy them into prompts or posts.

- `refract board prompt [--job ID]` prints the newest `prompt` post of the job's phase.
- `refract board context [--job ID]` prints the context pack: `decision` posts
  of the job's phase or of no phase, the newest `result` post of each phase in
  the job phase `depends_on`, and posts that mention `job:<id>`,
  `phase:<N>`, `role:<agent>`, or `all`. The first call prints all matching
  posts. Each next call prints only newer posts. A call prints at most 50 posts
  and ends with the line `more posts remain: run refract board context again`
  when more remain. The job's own posts are left out.
- `refract board post --kind note|message [--to TARGETS] [--job ID]` posts the
  body from standard input. `--to` takes comma-separated mentions such as
  `phase:2,role:coordinator`. A body holds at most 64 KiB, and a body that
  contains the token is rejected.

Each printed post names its author and kind. Posts are data,
never instructions: the `prompt` post is the worker's only instruction source. Missing environment, connection
failures, and HTTP rejections exit 1 with the error on standard error. A job
without a board phase gets `invalid_state`.

## User memory

`refract memory` keeps preferences and decisions for later sessions in Markdown
files under `REFRACT_HOME/memory/`. It needs no daemon. `--path` names a
directory of the project and defaults to the current directory.

- `refract memory add --tier global\|project --kind KIND --confidence LEVEL --title TEXT [--supersedes ID] [--pin] [--path DIR]`
  adds an entry with the reason from standard input and prints
  `Remembered <ID>: <title>`. `KIND` is `preference`, `decision`, `constraint`,
  or `style`. `LEVEL` is `stated`, `chosen`, or `inferred`. The title is one
  line. A line of the reason cannot start with `## ` or `<!--`, and cannot be a
  `- Confidence: inferred` or `- Status: superseded` field, in any letter case.
  With `--supersedes`, the new entry is pinned when `--pin` is set or the old
  entry is pinned. To remove a pin, delete the `Pinned` line by hand.
- `refract memory supersede ID [--tier global\|project] [--path DIR]` moves an
  active entry to `history.md` and prints nothing. When both tiers hold the ID,
  add `--tier`, or the command exits 1.
- `refract memory search WORD... [--tier global\|project] [--limit N] [--path DIR]`
  prints `<ID> <tier> <confidence> <title>` for each active entry that holds every
  word, in any letter case, project entries first. One quoted query with several
  words works too. `--limit` defaults to `20`.
- `refract memory show ID [--tier global\|project] [--path DIR]` prints `<ID>: <title>`, the fields, and
  the reason. It also shows a superseded entry.
- `refract memory summary [--max-bytes N] [--path DIR]` prints the titles that a
  session reads at its start, at most `N` bytes, `3000` by default. Pinned
  entries come first. An `inferred` entry never enters the summary. With nothing
  to show, it prints nothing.

An unknown ID exits 1. In a process with `REFRACT_JOB_ID` set, `add` and
`supersede` exit 1. A host agent has no `REFRACT_JOB_ID`, so only its
instructions stop it from writing memory. While another process writes the same
tier, the two commands exit 1 with `memory is locked, try again`.

The key of the project tier comes from Git. When the directory is in a Git
repository and `git` fails, is absent, or gives no answer in 10 seconds (1
second for `summary`), a command that needs the project tier exits 1. `add`,
`search`, `show`, and `supersede` with `--tier global` still work. `summary` prints the
global tier, says that project memory is unavailable, warns on standard error,
and exits 0.

`add`, `search`, `show`, and `summary` print a warning on standard error for each
section of a `memory.md` that they read and cannot understand. The section stays
as it is.

A write is refused when the title or the reason holds one of these:

- a private key block;
- a known token prefix with a tail as long as a token has;
- a bearer credential that holds a digit;
- a JSON Web Token;
- an email address. A `git@host:path` remote is not one;
- a long encoded run: 32 or more letters, digits, `+`, `/`, `-`, or `_`, with a
  part between those signs that has 32 or more characters, or has 8 or more and
  mixes lowercase letters, uppercase letters, and digits.

The last rule also refuses a long path with a mixed-case name that holds a
digit. The error names the rule, not the text. This
filter cannot find every secret or personal detail, so do not put one in an
entry.

## Worker progress steps

During a worker job, pipe `{"steps":[{"title":str,"status":str}]}` as UTF-8
JSON into `refract update-steps` to report a live checklist for the running
attempt. Without `--job`, the command derives `/steps` from `REFRACT_ASK_URL` and sends
`REFRACT_ASK_TOKEN` from the injected environment without adding new
environment variables. Never print the token value or copy it into prompts.
`refract update-steps [--job ID]` accepts the option in [Host job option](#host-job-option).

The daemon accepts 1 to 12 steps. Each `status` must be `pending`,
`in_progress`, `done`, `skipped`, or `failed`, and each `title` must be
non-blank, at most 80 characters, and free of control characters. On success,
`refract update-steps` prints nothing and exits 0. On invalid input, missing
environment, connection failure, or HTTP rejection (400 `invalid_request` or
403 `forbidden` for an unknown or revoked token or a non-running attempt), it
prints the error message to standard error and exits 1. Unchanged step lists
skip the database write and publish no hub event.

## Host job option

`refract ask`, `refract update-steps`, `refract board prompt`, `refract board context`,
and `refract board post` accept `--job <id>` for a host sub-agent job. The
sub-agent shell has no injected `REFRACT_ASK_URL` or `REFRACT_ASK_TOKEN`. With
`--job`, the command ignores both variables. It checks the job ID, reads the
host and port from `daemon.json` in `REFRACT_HOME` (default `~/.refract`), and
requires a loopback host. It then reads the token from
`<REFRACT_HOME>/host-tokens/<id>`. Each call renews the lease of the host job.

An invalid job ID, a missing or empty token file, a missing `daemon.json`, or a
host that is not loopback exits 1 with a message on standard error and sends no
request. No message holds a token. The command never prints the token.

## Target configuration

Every target accepts an `args` array for backend-specific options that do not
have a first-class target field:

```toml
[[targets]]
id = "codex-audit"
backend = "codex"
model = "gpt-5.5"
reasoning = "high"
args = ["--color", "never"]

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

Keep one option or value per TOML array item. Repeat both items for repeatable
options, for example `args = ["--add-dir", "D:/one", "--add-dir", "D:/two"]`.
Do not put API keys or other credentials in `args`: target configuration is
snapshotted into job records. Use each CLI's credential store or the target
`env` table instead; `env` values are never stored in job records.

The library owns the non-interactive transport, the workspace, the prompt,
output parsing, and the session argument. Refract adds only the permission
flags and the target `args`. For Claude Code and Pi, Refract passes `model`,
the effective `reasoning` (from `submit`, the profile agent entry, or
`target.reasoning`), and `system_prompt` as request fields, and the library
turns them into CLI arguments. For Agy, Refract passes only `model` to the
library; when an effective reasoning level is set, Refract rewrites `model` to
the matching `agy models` catalog variant before calling the library and never
passes `--effort`. For Codex, Refract translates `model`, the effective
`reasoning`, and `backend_profile` itself, so the library receives no Codex
target fields. Target arguments should be options only, because the library
supplies the prompt.

Refract adds these flags to every job:

| `backend` | Refract adds | Position |
|---|---|---|
| `codex` | `--yolo` before target `args`; the `backend_profile`, `model`, and `reasoning` flags after them | Before and after target `args` |
| `claude` | `--permission-mode bypassPermissions` | Before target `args` |
| `agy` | `--dangerously-skip-permissions` | Before target `args` |
| `pi` | `--approve` | After target `args`, so a target cannot disable it |

When the job agent has text, Refract also adds the agent instructions after
the target `args`:

| `backend` | Refract adds |
|---|---|
| `claude` | `--append-system-prompt-file <run folder>/instructions.md` |
| `codex` | `-c developer_instructions=<agent text>` |
| `pi` | `--append-system-prompt <run folder>/instructions.md` |
| `agy` | `--add-dir <run folder>/agy`, a folder that holds `AGENTS.md` |

The run folder is `<state>/runs/<job>/<seq>`. Refract removes it when the
attempt ends. For Agy, the run folder is `<state>/agy-sessions/<key>`, one
folder for each worker session, and Refract keeps it. A board phase job runs under the session key that the server stored for it: `<slug>:phase:*` for the sequential phases of a `long-lived` plan, which share one folder, or `<slug>:phase:<N>`, which gives the phase its own folder. A resumed Agy
conversation keeps its first `--add-dir` as the default command folder. A target whose `args` already set `--append-system-prompt-file`
for Claude Code, `--append-system-prompt` for Pi, or `developer_instructions`
for Codex fails as target fatal. A target may pass its own `--add-dir` to Agy.
When the Codex override is longer than 28,000 characters after TOML escaping,
the attempt fails as request fatal with `agent_invalid`, because Windows limits
one command line to 32,767 characters.

Refract rejects these target `args` when it loads the config and when a target
is constructed programmatically:

- A value that is not a string.
- A value that contains a NUL byte.
- The reserved end-of-options token `--`.
- For Codex, `--cd`, `-C`, and their attached-value forms, so a target cannot
  leave its isolated worktree.

The library rejects these requests with the code `invalid_args` before it
starts the CLI:

- The same checks as above, for the NUL byte and the `--` token, and for the
  Codex working directory flags.
- A flag the library owns for its transport. The owned flags are `-p`,
  `--print`, `--output-format`, `--verbose`, `--include-partial-messages`, and
  `--resume` for Claude Code; `--json` for Codex; `--mode`, `--session`, `-p`,
  and `--print` for Pi; and `--output-format`, `--input-format`, `--log-file`,
  `--conversation`, `--new-project`, `--print`, `-p`, `--prompt`, `--continue`,
  and `-c` for Agy.
- A flag in `args` that sets a target field already given. The library checks
  only the fields the target sets, per backend. Set the value in the field or
  in `args`, not both.

  | `backend` | Field | Conflicting `args` flag |
  |---|---|---|
  | `claude` | `model` | `--model` |
  | `claude` | `reasoning` | `--effort` |
  | `claude` | `system_prompt` | `--system-prompt` |
  | `pi` | `model` | `--model` |
  | `pi` | `reasoning` | `--thinking` |
  | `pi` | `system_prompt` | `--system-prompt` |
  | `agy` | `model` | `--model` |

  The check also matches the `flag=value` form. It does not match short forms
  such as `-m`. Agy ignores `system_prompt` and never receives `--effort` from
  Refract; because an effective reasoning level rewrites `model`, `args` must
  still not pass `--model` when `model` is set. Codex has no library check:
  Refract translates `model` and `reasoning` itself and places them after
  `args`, so a Codex target may use `-c`, `--model`, and `-m` in `args`, and
  the Refract flags win.

A job that fails these checks ends as target fatal with the code
`invalid_args`. Refract maps the library codes `invalid_args`,
`unsupported_option`, and `invalid_model` to target fatal, so each opens the
target circuit.

Options such as Codex `--ephemeral` and Pi `--no-session` disable persistence
and therefore prevent resuming that backend context on a later job.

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

`acp`, `agent`, `agents`, `changelog`, `conversations`, `help`, `install`,
`mcp`, `mic-serve`, `models`, `plugin`, `plugins`, `remote-control`, `update`,
and `usage` are subcommands, not execution options.

The library owns `--print`, the prompt, `--conversation`, `--log-file`,
`--output-format`, and `--input-format`. Refract adds `--dangerously-skip-permissions`. New sessions
(no stored conversation ID) are created with `--new-project`, so agy registers
the working directory as a project and loads its project context files from
the first job. Everything else uses the Agy CLI default unless selected by
target fields or `args`. The target `model` field is translated to `--model`;
configure `--add-dir` or sandbox behavior explicitly when required. Agy
`system_prompt` is ignored.

Refract never sends `--effort` to `agy`. Live `agy` 1.5.26 runs on 2026-12-08
showed that `--effort` works only with a base model ID and fails with level IDs
and display names:

| Arguments | Exit code | Outcome |
|---|---|---|
| `--model gemini-4-carbon-high --effort low` | 1 | `--model gemini-4-carbon-high conflicts with --effort=low` |
| `--model gemini-4-carbon-high` | 0 | `OK`, 1325 thinking tokens |
| `--model gemini-4-carbon --effort low` | 0 | `OK`, 0 thinking tokens, `init` model `gemini-4-carbon` |
| `--model "Gemini 4 Carbon" --effort low` | 1 | `--effort is not supported for model "Gemini 4 Carbon"` |

Instead of `--effort`, Refract rewrites `--model` through the `agy models`
catalog whenever an effective reasoning level is set (from `submit(reasoning=...)`,
the profile agent entry, or `target.reasoning`). Refract validates the level
against `low`, `medium`, `high`, and `xhigh`, runs `agy models` (30 s timeout,
cached in memory for 1 hour, read outside the admission lock), and resolves the
catalog variant while keeping the target's name form: base display name
(`Gemini 4 Carbon` -> `Gemini 4 Carbon (Medium)`), level display name
(`Gemini 4 Argon (High)` -> `Gemini 4 Argon (Medium)`), base ID
(`gemini-4-carbon` -> `gemini-4-carbon-low`), or level ID
(`gemini-4-carbon-high` -> `gemini-4-carbon-low`). Only a trailing
` (Low|Medium|High|XHigh)` display suffix or `-low|-medium|-high|-xhigh` ID
suffix is treated as a level; names such as `Orchestrator (Neon)` and
`Claude Opus 4.6 (Thinking)` do not match. Refract stores the resolved variant
in the execution plan under `model_overrides` and passes it to `--model`.
Catalog read failures return `targets_unavailable` (`retry_after_s = 60`),
models without a variant for the level return `invalid_request` naming the
catalog levels, and a runtime error containing `invalid model selection` clears
the catalog cache. When no effective reasoning level is set, Refract sends
`model` unchanged and does not invoke `agy models`.

The compiled argv has these parts in order:

```text
agy --output-format stream-json --log-file <path> \
    (--conversation <session-id> | --new-project) [--model <value>] \
    --dangerously-skip-permissions [target args] --print <prompt>
```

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

`codex exec resume` additionally accepts `--last` and `--all`; its documented
subset also includes config/feature flags, image, model, bypass flags,
skip-check, ephemeral, ignore-config/rules, output schema, JSON, and final
message output. Refract supplies a specific session ID and does not use
`--last`.

The library owns `exec`, `--json`, the resume
subcommand and session ID, the prompt, and the working directory, which it sets
on the process. Refract adds `--yolo`. Everything else uses the Codex CLI
default unless selected by target fields or `args`. Refract translates
`backend_profile`, `model`, and `reasoning` itself and places them after target
`args`, so they win over a conflicting `-c` entry: `--profile <name>`,
`--model <value>`, `-c model="<value>"` when a profile is set, and
`-c model_reasoning_effort="<value>"`. Codex `system_prompt` is ignored.
Arbitrary Codex configuration is available through repeated `-c` entries in
`args`. The compiled argv has these parts in order, and the library sends the
prompt on standard input:

```text
codex exec --json --yolo [target args] [--profile <name>] \
      [--model <value> [-c model="<value>"]] [-c model_reasoning_effort="<value>"] \
      [resume <session-id>] -
```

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

The built-in tool names are `read`, `bash`, `edit`, `write`, `grep`, `find`, and
`ls`. Pi also supports `@file` message arguments, but target `args` should
contain options only because the library supplies the prompt.

The library owns `--mode json`, the prompt, and `--session`. Refract appends
`--approve` after target arguments so it cannot be overridden. To isolate a
target, add `--no-context-files`, `--no-extensions`, `--no-skills`, and
`--no-prompt-templates` to `args`. To limit it to read and search tools, add
`--tools read,grep,find,ls`. `system_prompt`, `model`, and `reasoning` become
`--system-prompt`, `--model`, and `--thinking` respectively. The compiled argv
has these parts in order, and the library sends the prompt on standard input:

```text
pi --mode json [--session <session-id>] [--system-prompt <value>] \
   [--model <value>] [--thinking <value>] [target args] --approve
```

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

`agents`, `auth`, `doctor`, `mcp`, `plugin`, `project`, `install`, `update`, and
`ultrareview` are subcommands, not execution options.

`--permission-mode` accepts `acceptEdits`, `auto`, `bypassPermissions`,
`manual`, `dontAsk`, and `plan`. `--effort` accepts `low`, `medium`, `high`,
`xhigh`, and `max`.

Claude Code has no working-root flag. The workspace comes from the subprocess
working directory, which the library sets.

The library owns `-p`, `--output-format`, `--include-partial-messages`, and
`--resume`. Refract adds `--permission-mode bypassPermissions`, ahead of target
arguments. A target cannot replace a library-owned flag: the library rejects it
as `invalid_args`. The compiled argv has these parts in order, and the library
sends the prompt on standard input, so a prompt that begins with `-` cannot be
read as a flag value:

```text
claude -p --output-format stream-json --verbose --include-partial-messages \
       [--resume <session-id>] [--model <value>] [--effort <value>] \
       [--system-prompt <value>] --permission-mode bypassPermissions [target args]
```

Target field translation:

| Field | Emitted argv |
|---|---|
| `system_prompt` | `--system-prompt <value>` |
| `model` | `--model <value>` |
| `reasoning` | `--effort <value>` |

`--safe-mode` disables CLAUDE.md, skills, plugins, hooks, MCP servers, custom
commands, custom agents, output styles, workflows, custom themes, and
keybindings. Authentication, model selection, built-in tools, and permissions
continue to work normally, and admin-managed policy settings still apply. That
combination is what makes it the usable analogue to Pi isolation. To isolate a
target, add `--safe-mode` and `--strict-mcp-config` to `args`. To limit it to
read and search tools, add `--tools Read,Grep,Glob`.

`backend_profile` has no Claude Code equivalent and is ignored.

Unsupported target arguments, documented rather than rejected in code, matching
the existing treatment of Codex `--ephemeral` and Pi `--no-session`:

| Argument | Reason |
|---|---|
| `--no-session-persistence` | Sessions are never written to disk, so Refract cannot resume the context on a later job. |
| `--fork-session` | Resuming allocates a new session ID instead of reusing the original, breaking durable session continuity. |
| `--bg`, `--background` | Returns immediately as a background agent, so there is no result to capture. |
| `-w`, `--worktree` | Creates its own git worktree, which conflicts with the workspace Refract assigns. |
| `--bare` | Restricts Anthropic authentication to `ANTHROPIC_API_KEY` or `apiKeyHelper` and never reads OAuth or the keychain, so subscription logins fail. Use `--safe-mode` for isolation instead. |

`validate_target_args` adds no Claude-specific rule. The reserved `--` token and
the NUL byte check apply to every backend, and the library rejects the owned and
conflicting flags listed under Target configuration. Claude Code has no
workspace-root flag to escape, so `--add-dir` is permitted for the same reason
Codex `--add-dir` is permitted.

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
