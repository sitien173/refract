# Refract backends

Operator reference for `setting-up-refract`. Refract accepts exactly four
`backend` values; the daemon resolves each through `PATH`.

| `backend` | Detect | List models | `reasoning` becomes |
| --- | --- | --- | --- |
| `agy` | `command -v agy` | `agy models` | ignored; pick a model variant whose name carries the level, e.g. `"Gemini 3.1 Pro (High)"` |
| `codex` | `command -v codex` | no listing command; ask the user, or omit `model` to use the Codex default | `-c model_reasoning_effort=<value>` |
| `pi` | `command -v pi` | `pi --list-models` | `--thinking <value>` |
| `claude` | `command -v claude` | aliases such as `opus`, `sonnet`; see `claude --help` | `--effort <value>` |

Valid `reasoning` values belong to each CLI; confirm them in its `--help`
before writing them.

- `system_prompt` is passed to `pi` and `claude`.
- To isolate a `pi` worker from context files, extensions, skills, and prompt
  templates, set `args = ["--no-context-files", "--no-extensions",
  "--no-skills", "--no-prompt-templates"]`. Add `"--tools",
  "read,grep,find,ls"` to limit it to read and search tools.
- To isolate a `claude` worker from CLAUDE.md, plugins, hooks, and MCP servers,
  set `args = ["--safe-mode", "--strict-mcp-config"]`. Add `"--tools",
  "Read,Grep,Glob"` to limit it to read and search tools.

## Target fields

`id` and `backend` are required. Optional: `model`, `backend_profile`,
`reasoning`, `system_prompt`, `args`,
`max_concurrency`, `retry`, `env`. A `retry` policy without
`codes` or `patterns` retries nothing. Credentials stay in each
CLI's own store or in the target `env` table, never in `args`: target settings
other than `env` are snapshotted into job records.

## Profile fields

A profile maps agent names such as `worker-implement`, `code-review`,
`adviser`, and `general` to a target id, an ordered list of ids, or a table
with `targets`, `timeout_s`, `reasoning`, `strategy`, and `weights`.
Later ids in a list are fallbacks. `extends` inherits another profile. An agent
that no profile in the chain maps fails with `agent_unrouted`.
`[daemon].default_profile` must name a declared profile.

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

## Full reference

- Configuration examples, environments, target retry and restart policy:
  <https://github.com/sitien173/refract/blob/main/server/README.md>
- Per-backend CLI flags:
  <https://github.com/sitien173/refract/blob/main/server/CLI_ARGUMENTS.md>
