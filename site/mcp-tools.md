---
layout: default
title: MCP tools
nav_order: 5
---

# MCP tools

The daemon serves MCP at `http://127.0.0.1:8765/mcp`. Eight self-describing MCP tools cover the job lifecycle and the config:

| Tool | Purpose |
| --- | --- |
| `submit` | Queue a job with an agent and a prompt, or pass `from_job` to copy a finished job. Pass `reasoning` to override the profile or target reasoning level for every attempt. With `from_job`, only `target`, `fresh`, and `reasoning` may be set. |
| `wait` | Block until any of 1 to 16 listed `job_ids` finishes or asks a question |
| `cancel` | Stop a queued or running job; returns `cancel_status` |
| `answer` | Reply to a worker's pending question |
| `list` | Active and recent jobs, agents, and profiles for a project |
| `target`, `profile`, `agent` | List, get, add, edit, and delete targets, profiles, and agent files. See [Config tools](#config-tools) |

Jobs are admitted first in, first out, up to `max_jobs` across all projects. Several jobs in one project can run at once and edit the same checkout. Jobs that share a project, session, and agent run one at a time.

`wait` returns `{job, result, truncated, result_path, pending_question, failure_kind, error, next_target, model, duration_ms, tokens, attempts, steps}`; `steps` is the latest attempt's step list or null, `error` is the worker or server error text of a failed, cancelled, or interrupted job (redacted and cut to at most 2000 characters, and a cut error ends in `... [error text cut]`) and null otherwise, `timeout_s=0` reads a job at once, `job.reasoning` is the requested override, and each `attempts` entry carries `reasoning` (the attempt's effective level). `list` returns `{active, recent, agents, profiles}`; each active row includes `steps` (`{done, total, current}` or null), terminal rows omit `steps`, and each agent has `name`, `description`, `source`, and `rules`. A response stays below 9,000 UTF-8 bytes. A longer result is truncated and carries `truncated: true` and `result_path`; read the full text from that file. `cancel` returns `{job, cancel_status}`: `terminated` for a queued job, `requested` for a running job, and `already_terminal` for a finished job, which is never changed.

## Authentication

MCP bearer authentication is opt-in (`[daemon] mcp_auth = false` by default). When `mcp_auth = true`:

- On start, the daemon creates `~/.refract/mcp_token` once (`0600` on POSIX; inherited folder ACL on Windows) and reuses it across restarts.
- `~/.refract/daemon.json` includes `mcp_token` only while `mcp_auth = true`. Its `token` key remains fresh on each start for ownership and `/dashboard/api/shutdown`.
- Requests to `/mcp` must send `Authorization: Bearer <token>`; missing or wrong headers return HTTP 401. When `mcp_auth = false`, the `Authorization` header is ignored.
- `/ask`, `/dashboard`, and `/dashboard/api/*` do not use the MCP bearer token, and `refract status` still reports running when `/mcp` answers 401.

Host support when `mcp_auth = true`:

| Host | Behavior |
| --- | --- |
| Claude Code | `plugin/.mcp.json` sends `Authorization: Bearer ${REFRACT_TOKEN:-}`. Export `REFRACT_TOKEN="$(cat ~/.refract/mcp_token)"` before starting Claude Code. |
| Pi | `plugin/pi/extensions/refract.ts` reads `~/.refract/mcp_token` (or `REFRACT_TOKEN` if set) and passes the `Authorization` header to `registerMcpServer`. |
| Codex | `plugin/.codex-plugin/plugin.json` shares `plugin/.mcp.json`, and Codex does not expand `${REFRACT_TOKEN:-}`. Keep `mcp_auth = false` with the plugin `.mcp.json`, or configure a manual `[mcp_servers.refract]` entry with `bearer_token_env_var = "REFRACT_TOKEN"` in `~/.codex/config.toml` and export `REFRACT_TOKEN`. |
| Antigravity | `plugin/mcp_config.json` does not send auth headers. Keep `mcp_auth = false`. |

## Config tools

The `target`, `profile`, and `agent` tools read and change the config and the agent files. Each takes `path` (a directory in the repository), `action` (`list`, `get`, `add`, `edit`, or `delete`), and `scope` (`global` by default, or `project`).

| Tool | Changes | Main arguments |
| --- | --- | --- |
| `target` | `[[targets]]` in `~/.refract/config.toml` | `id`, `values` |
| `profile` | `[profiles.*]` | `id`, `extends`, `agents` |
| `agent` | `<scope>/agents/<name>.md` | `name`, `description`, `body` or `body_path`, `rules`, `fallback` |

- Each write uses a revision check, a lock, a `.bak` backup, and an atomic replace. Comments in the TOML file stay. A write that makes the config invalid returns `config_invalid` and changes nothing. A file that changed during the call returns `revision_conflict`.
- With `scope=project`, `target` accepts only `env` for a global target. `profile` and `agent` write the project file or the project agent file. These are the only writes that go into the project checkout: `<repo>/.refract/config.toml` with its `config.toml.bak` and `config.toml.lock` files, and `<repo>/.refract/agents/*.md`. A project path that a symbolic link sends outside `<repo>/.refract` returns `invalid_request` and writes nothing. The agent write lock lives under `~/.refract/locks`.
- A null value removes an optional key. The `agents` argument to `profile` accepts a target id, a list of target ids, or `{targets, timeout_s, reasoning, strategy, weights}` for each agent. The `profile` responses include `reasoning` and `strategy` on each entry and route. They include `weights` only when set. `edit` on an agent keeps each field that the call does not pass. For `profile` and `agent`, an explicit null for `extends`, `rules`, or `fallback` removes the value.
- `delete` returns `in_use` while a profile selects the target, a profile extends or defaults to the profile, or a profile key or another agent's `fallback` names the agent. `add` on an existing id returns `already_exists`. A missing id returns `not_found`.
- `target` masks `env` values as `"***"` while keeping keys. On `edit`, passing `"***"` keeps the value stored in that file; `"***"` on `add` or for a key missing from the written file returns `invalid_request`. Keep credentials in the CLI login where possible. Never put a credential in `args`, agent text, or rule text.
- `agent` accepts the agent text as `body`, or as `body_path`. `body_path` must be an absolute path to a regular, non-symlink UTF-8 file of at most 24,000 bytes inside the temporary directory of the daemon. Pass one of the two.
- `agent` `get` returns the start of a long body with `body_truncated`. A list that does not fit the 9,000-byte limit returns `truncated` and `omitted`.
- The tools are not read-only and not idempotent. Their annotations say so.
- The tools need `tomlkit`, which is now a core dependency.

## Recovery and Routing

- `submit(from_job=X)` runs a finished job again on `next_target`, the next healthy target in route order after the source job's last attempt. `submit(from_job=X, target=Y)` pins a target. With `from_job`, only `target`, `fresh`, and `reasoning` may be set. The source job must be terminal and not pruned. `fresh` defaults to null. Without `from_job`, null means false. With `from_job`, omitting `fresh` copies the source job's value, and an explicit `fresh=false` overrides a source job that used `fresh=true`. With `from_job`, an empty `reasoning` copies the source job's override; a non-empty `reasoning` replaces it and is validated again.
- When an attempt is `replay_safe`, the server retries on the same target when `retry.codes` or `retry.patterns` match, opens a fresh session on `context_overflow`, and falls back to the next target, all inside the same job. Each step is one `attempts` row with `reason` `retry`, `fresh_session`, or `fallback`.
- An attempt is `replay_safe` only when the target streams events, no `tool.started` event occurred, and the worker asked no question. A failed attempt that is not `replay_safe` gets one resume for each job when `failure_kind` is `transient`, the target streams, the driver reported a session ID, the error is not a timeout or an idle timeout, and the provider is not quota gated. The resume continues the same backend session on the same target with a fixed prompt. It is one `attempts` row with `reason` `resume`, and nothing follows it. Otherwise the job ends failed. Inspect the checkout before calling `submit(from_job=...)`. An attempt that is not `replay_safe` can still succeed.
- After a daemon restart, `running` jobs are `interrupted`, `open` questions are `expired`, and `queued` jobs resume. Nothing re-runs by itself.
- An open circuit skips a target until its cooldown ends. When no target is available, the error is `targets_unavailable` with `retry_after_s`.
- Errors return `code`, `message`, and `next_action`. `invalid_request` means the arguments did not match the schema, named an unknown target, or passed an unsupported `reasoning` level.

The full contract for Coordinator agents is in [`tool-contract.md`](https://github.com/sitien173/refract/blob/main/plugin/skills/coordinating-work/references/tool-contract.md).

## Worker questions

Each worker gets `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN` in its environment. Running `refract ask "<question>"` blocks until the Coordinator calls `answer` or `ask_timeout_s` passes. Running `refract update-steps` reads `{"steps":[{"title":str,"status":str}]}` from standard input and updates the live checklist for the running attempt on `/steps`. The worker's tool shell must have `refract` on `PATH`.

`refract serve` removes `REFRACT_TOKEN` from its environment at startup, and target `env` rejects `REFRACT_TOKEN` alongside `REFRACT_ASK_*` keys, so workers do not inherit `REFRACT_TOKEN` through the process environment. Workers still run as the same local user and can read `~/.refract/daemon.json`.

Source: [server/README.md](https://github.com/sitien173/refract/blob/main/server/README.md)
