# Changelog

## Unreleased

- Removed the Board, Targets, and Insights views and view navigation bar from the web dashboard; `/dashboard/board`, `/dashboard/targets`, and `/dashboard/insights` now open the Console view.
- Breaking: removed the `card_create`, `card_move`, and `card_list` MCP tools, the `unknown_card` error code, the `/dashboard/api/cards` and `/dashboard/api/cards/{card_id}` routes, and the card store. The server now exposes 8 MCP tools, and `refract tui` reads project roots from `options.projects` of `GET /dashboard/api/jobs?limit=1`.
- Breaking: the database schema is now version 3. On start, the daemon backs up a version 2 database to `refract.db.2.bak` and migrates it in one transaction that drops `card_moves`, `card_jobs`, and `cards` and adds the nullable `attempts.steps` column. A version 1 database migrates to version 2 (with backup `refract.db.1.bak`) and then to version 3. Downgrading to an older daemon retires a version 3 database to `refract.db.3.bak` and starts an empty database.
- Added `refract update-steps` and loopback `POST /steps` so workers can post a live progress checklist (1 to 12 steps with status `pending`, `in_progress`, `done`, `skipped`, or `failed`) using `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN` with no new environment variables. The daemon writes changed lists to the running attempt, skips unchanged lists without publishing a `steps` hub event, returns `steps` from the dashboard job detail API and top-level MCP `wait`, returns a `{done, total, current}` summary on active MCP `list` rows only, never copies steps in `submit(from_job=...)`, and clears `steps` during 7-day retention pruning.
- The web dashboard job detail shows a live Steps checklist above the transcript when the latest attempt has steps, with distinct icons for all five statuses and screen-reader labels.
- Replaced plugin card and board rules (`board.md` and `card_refs`) with `refract update-steps` rules in `plugin/shared/worker-contract.md` and native host task-list progress rules in `plugin/skills/coordinating-work/references/progress.md`.

## 4.1.2 - 2026-12-05

- Added the optional `review_of` parameter to `submit` so a review job never runs on a model that wrote the code. Pass 1 to 16 distinct terminal job IDs to exclude every target whose `backend` and `model` match any attempt of a listed job, including failed attempts. When no independent target remains, `submit` returns `agent_unrouted` naming `review_of` and the excluded targets. Combining `review_of` with `from_job` returns `invalid_request`, and `submit(from_job=...)` on a review job applies the stored exclusion again against the current profile. Updated the review skill to pass `review_of` with the phase implement and `FIX:` job IDs and to fall back without `review_of`, capping Quality at `PASS_WITH_DEBT`, when `review_of` returns `agent_unrouted`.

## 4.1.1 - 2026-12-04

- Added the `reporting-issues` skill and the `/refract:report-issue` command. The Coordinator notes problems in Refract itself, proposes at most 3 issue drafts per session at a natural stop, runs a redaction check, and posts to `sitien173/refract` only after the user approves the exact text. `git config refract.issues off` turns proposals off. Added the `bug_report.yml` and `enhancement.yml` issue forms.
- Breaking: renamed the plugin skill `coordinating-multi-model-work` to `coordinating-work`. Its references moved to `plugin/skills/coordinating-work/references/`. Update instructions that name the old skill.
- Added Executors for plan execution: `external` runs jobs through Refract as before, `subagent` uses host sub-agents, `inline` runs everything in the Coordinator session, and `hybrid` implements locally and reviews through Refract. Set the default with `git config --local refract.executor` or pass `--executor` to the execute commands. An unavailable Executor falls back in the order `external`, `subagent`, `inline`.
- Added Rigor levels: `quick` skips plan and review, `reviewed` adds one independent review without plan files, `planned` skips the quality review, and `full` keeps the three gates. `using-refract` now emits `Rigor:` instead of `Scope: direct | coordinated`.
- Breaking: removed the plugin skills `debugging-with-runtime-evidence` and `using-git-worktrees` and the `/refract:debug` command. A bug now routes to direct or coordinated work, then `verifying-before-completion`. The worktree steps for a multi-phase wave now live in `references/waves.md`.

## 4.1.0 - 2026-12-02

- Added the MCP tools `target`, `profile`, and `agent`. Each lists, gets, adds, edits, and deletes targets, profiles, or agent files. They write through the same strict path as the TUI: a revision check, a lock, a `.bak` backup, and an atomic replace. The server now has 11 tools. `target` returns `env` values into the model context, so keep credentials in the CLI login where possible.
- Added `scope=project` to the config tools. It writes only `<repo>/.refract/config.toml` with its `config.toml.bak` and `config.toml.lock` files, and `<repo>/.refract/agents/*.md`. These are the only writes that Refract makes into the project checkout. A project path that a symbolic link sends outside `<repo>/.refract` is refused, and the agent write lock lives under `~/.refract/locks`.
- Added the error codes `already_exists`, `in_use`, and `revision_conflict`.
- Added the agent frontmatter key `fallback`. When the profile does not map an agent, `submit` uses the route of its fallback agent. The job keeps the original agent, and `wait` returns `route_agent`. If neither agent has a route, `submit` returns `agent_unrouted` and names both.
- Changed profile loading to tolerate errors. An invalid agent entry removes only that entry. A profile with a cycle, an unknown parent, or no content is removed with each profile that extends it. `list` shows each issue under `profiles.issues`, and `refract doctor` reports `profile_issues` and exits 1. `default_profile` loads when the profile is declared, and `submit` for a removed profile returns `config_invalid`.
- `tomlkit` is now a core dependency of the server, because the config tools need it in the daemon.
- Added the plugin references `config-tools.md` and `writing-agents.md`.

## 4.0.0 - 2026-12-02

- Breaking: agents replace workflows. `submit` takes `agent` instead of `workflow`, and a call that passes `workflow` returns `invalid_request`. The starter agents `worker-implement`, `code-review`, `adviser`, and `general` replace `implement`, `review`, `consult`, and `other`. The `JobSummary` field `workflow` is now `agent`. Update the plugin and the server together: a 3.x plugin cannot submit jobs to a 4.0 server.
- Added user-defined agents in `~/.refract/agents/*.md` and rules in `~/.refract/rules/*.md`. A file in `<repo>/.refract/agents` or `<repo>/.refract/rules` overrides the global file with the same name. Agent frontmatter has `name`, `description`, and an optional `rules` list. Without `rules`, an agent gets every rule, and `rules: []` gives it none. An invalid rule file makes each agent that uses it invalid, including every agent without `rules`. Refract adds the agent text and its rules after the default system prompt on every backend: `--append-system-prompt-file` for Claude Code, `-c developer_instructions` for Codex, `--append-system-prompt` for Pi, and `--add-dir` with an `AGENTS.md` file for Agy. The files live in `<state>/runs/<job>/<seq>` and are removed after each attempt. A Codex override longer than 28,000 characters after escaping fails the attempt as request fatal.
- On start, the daemon creates a missing `~/.refract/agents` or `~/.refract/rules` directory with the 4 starter agents and the starter rules `testing`, `coding-style`, and `security`. It never changes a directory that exists.
- `submit` returns the new error codes `unknown_agent` and `agent_unrouted`, and `config_invalid` for an invalid agent or rule file. `refract doctor` reports invalid files under `agent_issues` and exits 1 when any exist.
- Breaking: the MCP surface has 8 tools. `get` is removed; call `wait` with `timeout_s=0` to read a job at once. `wait` now returns `attempts`. `list` returns `{active, recent, agents, profiles}`: `workflows` and `guidance` are removed, and each agent has `name`, `description`, `source`, and `rules`.
- Breaking: the config file must set `schema_version = 4`, and profiles map agent names. Rename the profile keys `implement`, `review`, `consult`, and `other` to `worker-implement`, `code-review`, `adviser`, and `general`. A config with `schema_version = 1` or an old key fails with `config_invalid` and a hint that names the renames. `server/config.v3.toml` is now `server/config.v4.toml`.
- Breaking: the database schema is now version 2. On first start, the daemon copies `refract.db` to `refract.db.1.bak` and migrates it in place. Old jobs keep their history under the new agent names.
- Breaking: Refract no longer reads `task_guide.json`, and `task_guide.json.example` is removed. Delete `~/.refract/task_guide.json` and any `<repo>/.refract/task_guide.json`.
- Breaking: the dashboard HTTP API uses `agent` in job JSON, the `agent` jobs filter key, and `by_agent` in Insights. The retry action rejects `workflow` with `invalid_request`. The dashboard and the TUI jobs screen show Agent instead of Workflow.
- A truncated `wait` result now leaves 512 bytes of room below the 9,000-byte limit for envelope fields that the transport can add.
- The plugin skills and the tool contract use the agent names and document 8 tools.
- Updated locked dependencies to fix open security advisories: `pyjwt` 2.13.0 to 2.15.1, `anyio` 4.14.0 to 4.16.0, `cryptography` 49.0.0 to 50.0.2, `opentelemetry-api` 1.45.1 to 1.45.2, and the dashboard dev dependency `source-map-js` 1.2.1 to 1.2.4.
- Added `refract tui`, a terminal UI in the optional `tui` extra. The Config tab edits the global config and project `.refract/config.toml` files, keeps comments and formatting, validates the result, shows a diff, and saves with a revision check, a lock, a `.bak` backup, and an atomic replace. It flags keys that need a daemon restart. The Jobs tab lists and filters jobs, shows the detail and live transcript, and cancels, retries, and answers jobs. The Targets tab shows target health, and the Daemon tab shows doctor output and starts, stops, and restarts the daemon. `refract doctor` and `refract status` output is unchanged.

## 3.0.9 - 2026-11-22

- Every stored stream event now carries `ts`, an integer in epoch milliseconds. Transcript reads at a cursor seek to the cursor instead of scanning from the first line. The dashboard events stream now emits a `running` signal when a job starts.
- The job stream now stores assistant thinking, tool output, file-change paths, and notices. Tool input strings, tool output, notice messages, file paths, and each thinking block are redacted and then capped at 20,000 characters, and a capped event carries `truncated: true`. Tool input values under sensitive keys such as `password` or `token` are replaced. Thinking deltas are merged and written at least once per second, so the live transcript shows thinking as it happens. This corrects the 3.0.4 entry that says tool output is no longer stored.
- `attempt.finished` stream events now carry `cost_usd` and `num_turns` when the backend reports them. The dashboard job detail now includes `timeout_s` and `target_count`; MCP `get` is unchanged.
- The dashboard transcript reducer now builds typed rows for thinking, tools, file changes, and notices, merges thinking deltas into one row, pairs tools without an entity id with the oldest running tool of the same attempt, marks tools still running after a job ends as interrupted, and computes run statistics. Switching jobs no longer shows the previous job's rows for one render.
- The dashboard transcript is now a collapsible timeline with per-kind icons, All and Tools filters, and Expand all and Collapse all. Assistant text is expanded, thinking and tool rows are collapsed unless running or failed, and your toggles persist as events arrive. It follows the tail while you are at the bottom and shows a Jump to latest button after you scroll up; the 50-row window is removed. Prompt, result, and completed assistant text render as sanitized markdown with a Rendered and Raw toggle and copy buttons on code blocks; HTML is shown as text.
- The dashboard job detail now has an execution progress strip above the tabs: the current step with a shimmer bar while the job runs, elapsed time against `timeout_s`, tool and turn counts, attempt number, targets, a context bar, token counts, and cost. Finished jobs show final values without the shimmer, and the shimmer stops under reduced motion.
- Refract now requires coding-agent-cli 0.2.3. Antigravity tool start and completion events share an entity id, so each tool shows as one transcript row, and Claude emits one start event per tool.

## 3.0.8 - 2026-11-15

- Upgraded `coding-agent-cli` from 0.2.1 to 0.2.2. Agy now runs with `--input-format stream-json` and `--print=` as its last argument, and receives the prompt on stdin as a stream-json `user` event instead of as an argument.
- Added the plugin skill `debugging-with-runtime-evidence` and the `/refract:debug <symptom>` command to find a bug's cause from runtime logs before any fix. `using-refract` routes a bug with a non-evident cause to the skill.

## 3.0.7 - 2026-11-15

- Removed the target `context_window` setting. A config that still sets it fails to load; delete the line. `result.tokens.context_window` now always comes from the backend.
- Upgraded `coding-agent-cli` from 0.1.0 to 0.2.1. Codex options, including `--profile`, still come before `resume`, so resumed Codex jobs keep working with `backend_profile`. A run that stops at a CLI turn or budget limit now fails as target fatal with `error_code` `max_turns` or `budget`, where 0.1.0 reported it as retryable. A job result now holds the final assistant message rather than all assistant messages joined, and Codex attempts record no model or context window; `context_used` falls back to input plus output. The structured-streaming check now runs a CLI's `--version` and `--help` and no longer reads the help text, so a Codex too old for `exec --json` fails at run time instead of falling back to final-only output. Agy output that only says the CLI is not logged in now fails as retryable `execution_error` instead of target fatal `auth`.

## 3.0.6 - 2026-11-15

- Breaking: rebuilt the server core on schema v1 with a 9-tool MCP surface. The tools are `submit`, `get`, `wait`, `cancel`, `answer`, `list`, `card_create`, `card_move`, and `card_list`. `retry` is gone; call `submit(from_job=...)`, which takes only `target` and `fresh`. `wait` takes `job_ids` (1 to 16) and returns the first ready job. `get` reads a job without waiting. `cancel` returns `cancel_status`. A response stays below 9,000 UTF-8 bytes, and a longer result carries `truncated: true` and `result_path`. When an attempt is `replay_safe`, the server retries, opens a fresh session, and falls back to the next target inside the same job, with one `attempts` row per step. The config file must set `schema_version = 1`; add that line to `~/.refract/config.toml` by hand, or the daemon will not start. `--allow-remote` is removed, and `refract serve` refuses a non-loopback host. A database with another `user_version` is renamed to `refract.db.<user_version>.bak` on first start, and a new database is created. A retry policy without `codes` or `patterns` retries nothing. A schema v1 database created before commit `45139dd5` lacks `jobs.next_target` and must be recreated; v1 was never released.
- Breaking: removed cost estimates and the remote pricing fetch. `refract stats --json` and `GET /dashboard/api/stats` no longer include `estimated_cost` or `currency`, `refract stats` omits the Estimated cost line, and the Insights view no longer shows the cost card or unpriced-model notice.
- Removed `REFRACT_PRICING_FETCH` and the daily pricing fetch; a config that still has `[pricing]` now fails to load as an unsupported section. Token grouping still strips provider prefixes (`provider/model` merges with `model`), though models that only a pricing alias joined may now show as separate rows. A leftover `~/.refract/pricing.toml` file may be deleted by hand.
- Removed product telemetry: the `refract telemetry` command, the `/dashboard/api/telemetry` endpoint, and the `[telemetry]` config section are gone. A config that still has `[telemetry]` fails to load. Rows left in `telemetry_outbox` and the `telemetry_id` and `telemetry_heartbeat` files in the state directory may be deleted by hand.
- Removed pre-release config keys now fail as unknown keys or sections without a replacement hint, and an old `retry.codes` value is accepted without a migration error (though it never matches) until a later round validates codes.
- Breaking: `refract update` no longer applies updates, stops the daemon, or syncs host caches, and now prints the server and per-host update commands.
- Removed `--force` from `refract update`.
- The update cache (`update-check.json`) no longer carries `latest_commit` or `components`.
- Removed the generic `systematic-debugging` and `test-driven-development` skills and the unused `refract-stats` script from the plugin; `verifying-before-completion` remains, and the SessionStart hook no longer reads `latest_commit`.
- Fixed the Antigravity skill table in `plugin/README.md` to use the `refract:` prefix (`refract:brainstorming`, `refract:writing-plans`, `refract:executing-plans`, `refract:executing-plans-autonomously`).

## 3.0.5 - 2026-11-13

- `/mcp` now serves MCP protocol 2026-07-28 on `mcp` 2.3, pinned as `mcp>=2.3,<2.4`. Requests for 2026-07-28 are stateless, with no `initialize` call and no session. Clients from 2025 still use `initialize` and `Mcp-Session-Id` sessions on the same URL.
- Sessions for 2025-era clients no longer expire while idle. `create_application` passes `session_idle_timeout=None`.
- `server/discover` no longer reports `listChanged: true` or `resources.subscribe: true`, and `subscriptions/listen` is refused. Refract sends no change notifications and supports no resource subscriptions.
- For protocol 2026-07-28 only, `tools/list` now carries a cache hint with `ttlMs` 300000 and `cacheScope` `"private"`. Responses to 2025-era clients carry no cache hint.
- When product telemetry is enabled, it now counts the MCP client name from the request `_meta` key `io.modelcontextprotocol/clientInfo` on 2026-07-28. Before, only `initialize` supplied it. 2025-era clients still use `initialize`.

## 3.0.4 - 2026-11-12

- Breaking: backends now run through the `coding-agent-cli` library, a new dependency. `server/src/refract/backends/` is gone and `server/src/refract/drivers.py` adapts the library. Refract still adds the permission flags: `--yolo` for Codex, `--permission-mode bypassPermissions` for Claude Code, `--dangerously-skip-permissions` for Agy, and `--approve` for Pi.
- Error codes now come from the library. Config loading rejects a removed `retry.codes` value and names the replacement: `no_agent_messages` becomes `no_output`, `fatal_backend` becomes `auth`, `invalid_model`, or `service_error`, `bad_cd` becomes `bad_cwd`, and `request_fatal` becomes `no_output`. See the retry codes table in `server/README.md`.
- Auth failures at exit status 1 for Claude Code, Codex, and Agy are now target fatal. They are not retried and the circuit opens at once. Before, they were retried and counted toward the circuit threshold.
- Codex empty output is now retryable with code `no_output` and counts toward the circuit breaker. Before, it was a request fatal failure.
- Codex `system_prompt` and Agy `reasoning` and `system_prompt` are still ignored, as before.
- Tool output is no longer stored in the job stream for Codex, Pi, and Agy. Claude Code no longer stores a `tool.completed` row per tool call.
- Error messages changed, so `retry.patterns` written against the old text may stop matching. A missing CLI now reads `'<backend>' was not found on PATH`, and a nonzero exit reads `command exited with status <n>` followed by the stderr tail.
- Agy replies now store only the final text. Agy success at exit 0 no longer returns the `warning` code.
- Removed the `isolated` and `read_only` target settings. A config that still sets either key fails to load with a message pointing to `args`. Put the backend options in `args` instead: for Pi, `--no-context-files --no-extensions --no-skills --no-prompt-templates` and `--tools read,grep,find,ls`; for Claude Code, `--safe-mode --strict-mcp-config` and `--tools Read,Grep,Glob`. Pi targets now always receive `--approve`, and Pi targets may load extensions, skills, and prompt templates through `args`. Queued jobs that were planned with either setting fail instead of running without the restriction; retry them after updating the config. The dashboard no longer shows the two fields.
- Jobs in the same project now run concurrently up to `max_jobs` instead of one at a time. Concurrent jobs share the project checkout and can edit the same files. Jobs that share a project, session, workflow, and target still run one at a time so they never resume one backend session at once.

## 3.0.3 - 2026-11-12

- `refract install -p agy-ide` no longer needs a local `--source`. Without `--source`, or with a URL, it shallow-clones the repository into a temporary directory with `git`, copies the plugin, and deletes the clone. `-p all` now installs `agy-ide` instead of skipping it when the source is remote.
- The coordinator now decides whether a fix needs a re-review. Fixes for security, data loss, migration, concurrency, authentication, or public interface findings, and fixes that change more than the finding names, are re-reviewed. The coordinator closes other fixes itself and records the decision in `journal.md`. The review-fix loop allows one automatic fix cycle instead of two, then hands remaining blocking findings to the user. In autonomous runs, blocking findings still open after a second fix cycle are a hard stop.
- Each kind of test now runs once per phase. Implement workers run targeted tests per task and the `Done When` commands once at the end. The coordinator runs the declared commands once before review and passes the results to the reviewer. Reviewers run a test only to reproduce a suspected blocking finding, and open with the `# CODE QUALITY REVIEW` status block. After a fix, the coordinator reruns only the affected checks, then the full declared commands once when it finalizes the phase.

## 3.0.2 - 2026-11-12

- The SessionStart hook and skills name Refract MCP tools by the `refract` server instead of a host-specific prefix, so every host resolves them without colliding with same-named tools from other servers. Antigravity no longer receives the Claude Code tool name.
- Add `refract stop` and `refract restart` with optional force, and report the daemon PID in `refract status`.
- Opt-in product telemetry. It is off by default and follows `DO_NOT_TRACK=1`, then `REFRACT_TELEMETRY`, then `[telemetry] enabled`. Events queue in a local outbox and go to the fixed collector at `https://cf-api-gateway.sitienbmt.workers.dev/refract-collector`. Prompts, results, project paths, and target `args` and `env` values are never collected as payload fields, and error text is redacted for target values and paths, but it may still carry prompt or code fragments. `refract telemetry` shows the decision and the exact next batch. See the Telemetry section of `server/README.md`.
- Local usage stats from a `job_metrics` table kept for 365 days: work delegated, failover saves, tokens by backend, model, and target, and estimated cost from a price file that the daemon fetches every 24 hours and caches at `$REFRACT_HOME/pricing.toml`. The fetch ignores telemetry consent, sends no usage data, and `REFRACT_PRICING_FETCH=0` turns it off. A leftover `[pricing]` config section is ignored with a warning. `refract stats [--days N] [--json]` and `GET /dashboard/api/stats` serve them. Provider-prefixed and aliased model names merge into one row.
- Dashboard Insights view at `/dashboard/insights` with a 1, 7, 30, and 365 day window.
- Database schema 20 adds the `job_metrics` and `telemetry_outbox` tables and migrates schema 19 and 18 databases in place. Refract 3.0.1 and older refuse a schema 20 database and leave it unchanged, so keep a copy of `refract.db` before you upgrade if you may go back.
- Database schema 21 adds `job_metrics.profile` and migrates schema 20, 19, and 18 databases in place, backfilling the profile from jobs still stored. The Insights stats payload gains `work_delegated.breakdown`, a list of job counts by profile, workflow, target, and state. Refract versions that support only an older schema refuse a schema 21 database and leave it unchanged.
- Readable, project-grouped console rows in the dashboard: jobs show a `workflow · session` title with a `target · relative time · short id` meta line, organized into collapsible per-project sections.
- Dashboard Board and Targets grouping: the Board project selector lists project roots, 'All projects' organizes cards into collapsible per-project swimlanes, card details open in a centered modal dialog, and targets are grouped by backend with target and healthy counts.
- Dashboard Insights chart and breakdown improvements: continuous zero-filled daily ranges, labelled y axis with gridlines, window-thinned x-axis date labels, full-width legend, accessible hover and focus tooltips with roving tabindex for annual views, and an expanded breakdown table by profile, workflow, target, and state replacing the separate jobs by state table.
- `refract install -p <host>` and `refract uninstall -p <host>` install and remove the plugin for `claude`, `codex`, `agy`, and `pi` by running each host's own CLI, with `--scope`, `--dry-run`, and `--source`. The repository now ships a Codex marketplace manifest at `.agents/plugins/marketplace.json`.
- `refract install -p agy-ide` and `refract uninstall -p agy-ide` install and remove the plugin for the standalone Antigravity IDE by copying it to `~/.gemini/config/plugins/refract/` (`user`) or `<cwd>/.agents/plugins/refract/` (`project`), the one host Refract installs by writing files itself. `--source` must be a local path, `-p all` includes it only when the IDE is detected, and uninstall removes only a directory that carries Refract's ownership marker.
- The plugin now ships `plugin/plugin.json`, a copy of `.antigravity-plugin/plugin.json`, because the standalone Antigravity IDE loads a plugin only when `plugin.json` sits at its root.

## 3.0.1 - 2026-11-10

- Documentation site in `site/`, built with Jekyll and Just the Docs and deployed to GitHub Pages.
- `refract update` no longer reports an update forever after an editable clone install moves to a new version: it reinstalls the server when its package metadata version differs from the clone.
- `refract update --check` compares a Pi GitHub package against the version Pi checked out, not the server version.

## 3.0.0 - 2026-11-09

First public release.

- Three-gate workflow: brainstorm a design, write a phase plan, then execute and review each phase.
- Worker backends for Codex, Claude Code, Pi, and Antigravity.
- Profiles that map each workflow to an ordered list of targets, with a circuit breaker for unhealthy targets.
- Independent review on a different target from implementation.
- Parallel waves that run independent plan phases in separate Git worktrees.
- Durable jobs, sessions, and results in a local SQLite store.
- Worker questions to the Coordinator through `refract ask`.
- Live dashboard for transcripts, cancel, retry, and answer.
- Host plugin for Claude Code, Antigravity, Codex, and Pi.
