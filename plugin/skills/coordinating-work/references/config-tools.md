# Config Tools

Use `target`, `profile`, and `agent` only when the user asks to change Refract config or agents. These tools change files outside the repository code. Each call is a write unless `action` is `list` or `get`.

## Arguments

| Tool | Own arguments |
|---|---|
| `target` | `id`, `values` |
| `profile` | `id`, `extends`, `agents` |
| `agent` | `name`, `description`, `body`, `body_path`, `rules`, `fallback` |

Every tool takes `path`, `action` (`list`, `get`, `add`, `edit`, or `delete`), and `scope` (`global` or `project`). `scope` defaults to `global`.

## Rules

1. Get the user's approval before any `add`, `edit`, or `delete`. Say which file the call changes.
2. Call `list` or `get` first. Do not guess an id or a name.
3. `scope=project` writes only `<repo>/.refract/config.toml` with its `config.toml.bak` and `config.toml.lock` files, and `<repo>/.refract/agents/*.md`. It is the only write into the project checkout. A link that leaves `<repo>/.refract` is refused.
4. With `scope=project`, `target` accepts only `env` for a global target.
5. A null value removes an optional key. For `profile` and `agent`, an omitted argument keeps the current value.
6. `target` masks `env` values as `"***"` while keeping keys. On `edit`, pass `"***"` to keep a key already stored in that file; `"***"` on `add` or for a key missing from that file returns `invalid_request`. Never write a credential into `args`, agent text, or rule text, and do not repeat any `env` value you pass in a message, a card, or a plan file.

## Profile issues

A profile with an error stays out of use but does not stop the daemon. `list` shows each issue under `profiles.issues`. A `submit` that uses a removed profile or entry returns `config_invalid`. Fix the issue with `profile` `edit`, then call `list` again.

## Errors

| Code | Safe next action |
|---|---|
| `already_exists` | Use `action=edit`, or choose a new id. |
| `not_found` | Call `list` and use a listed id or name. |
| `in_use` | Remove each reference that the message names, then call `delete` again. |
| `revision_conflict` | Another writer changed the file. Call the tool again. |
| `config_invalid` | Correct the value at each `loc` that the message names. The tool changed nothing. |
| `invalid_request` | Match the schema. Pass `body` or `body_path`, not both. |

If a mutation call fails with a lost response or `response_too_large`, call `get` before you repeat the call.
