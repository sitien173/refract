# Review Strategy Design

**Status:** Confirmed 2026-12-29
**Consultation:** Cross-advise with `openai` (job `b933bd66-f634-40d6-9440-85438b6585ba`) and `google` (job `1e9c635a-c7da-46a3-935f-1004908b4cdc`). Both support the strategy values and the phase mark. Both require an exact patch scope and a durable review record. One proposal was rejected, see Chosen Approach.

## Purpose

- Remove the `refract:reviewer` sub-agent.
- When the host agent implements a plan (Executor `hybrid`), run the quality review with the review feature of the host harness, `/code-review`.
- Let the user choose how often the quality review runs.
- Make advice in `brainstorming` a user decision, not an automatic job.

## Users and Success Criteria

Users are people who plan and execute work with the Refract plugin in Claude Code.

- No shipped file names `refract:reviewer`, and `plugin/agents/reviewer.md` does not exist.
- Under `hybrid`, a phase review runs `/code-review` on the exact checkpoint patch. The board shows its job, and the server stores its findings as the `result` post.
- The plan follow-up offers `phase`, `big`, `plan`, and `off`, with `phase` as the default.
- `brainstorming` submits no `advise` job without a user answer that asks for it.
- The plugin, server, and repository checks in AGENTS.md pass.

## Constraints, Invariants, and Non-Goals

Invariants:

- Specification review and worker checks run for each phase under every strategy.
- Refract makes no commit, and Git stays optional.
- A phase that the Coordinator implemented itself has the highest Quality status `PASS_WITH_DEBT`.
- Boards that exist now stay readable, and the database schema does not change.
- The host job role `review` stays in the hook and the server.
- Text that `plugin/tests/test-contracts.sh` pins, and its line caps, change only together with the test.

Non-goals:

- Host jobs or submitted jobs that have a board but no phase.
- A Git snapshot range for reviews.
- A change to the review of Executor `external`, except for the strategies and the fallback order.
- Descriptions or vendor names for profiles.

## Chosen Approach

Approach B: plugin changes, plus a server change to `list`.

- Rejected A, plugin only: the user wants dashboard visibility and an exact profile list.
- Rejected C, Git snapshot range: a test showed that `/code-review` accepts a patch file as its target.
- Rejected adviser proposal: bind each whole-plan fix to the phase that owns the file. The whole-plan review belongs to the last open phase, so the job, the status, the debt, and the fix job use the existing phase row.

## Architecture and Data Flow

### Review gate

| Executor | First reviewer | Fallback |
|---|---|---|
| `hybrid` | `/code-review` | External `review` job |
| `external` | External `review` job | `/code-review` |

1. The Coordinator captures the `candidate` and gets `patch_path` from `checkpoint(op="diff")`.
2. The Coordinator sets the phase status to `reviewing`, then calls the Skill tool with `code-review`. The arguments are `--include-nits`, the target text, and the marker line `[refract-job plan=<slug> phase=<N> role=review]` on its own line, not first and not last.
3. The target text names `patch_path`, the acceptance criteria, the check results, and the reviewer rules. It forbids a review of other changes and forbids edits. It holds no implementation conversation.
4. The `PreToolUse` hook also matches `Skill`. For `code-review` with a marker, it opens a host job with role `review` and agent name `code-review`, and replaces the marker with `Refract job ID: <id> (code-review)`.
5. Claude Code joins the argument lines into one line of the first user entry, and that entry has `isMeta: true` and `parentUuid: null`. The `SubagentStop` hook finds the text `Refract job ID: <id> (code-review)` anywhere in that first entry. For such a job, any non-empty final message closes the job as `succeeded`, because the report format changes with the effort level. The ERP and `# CODE QUALITY REVIEW` rules stay for all other jobs.
6. The Coordinator reads the reply with `wait`, confirms an empty diff against the reviewed candidate, and triages the findings. `important` enters triage as blocking, and `nit` as non-blocking.

The call uses no `--fix`, no `--comment`, and no `ultra`. It passes no effort level, so `/code-review` reuses the level that the user typed last.

Quality can be `PASS` when the review ran in a separate context on a phase that a host agent implemented.

### Strategies

The board state key `quality_review` holds the strategy.

| Value | Phases with a quality review | Review range |
|---|---|---|
| `phase` (default) | Each phase | Phase `base` to `candidate` |
| `big` | Phases with `**Scope:** big` | Phase `base` to `candidate` |
| `plan` | The last open phase, for the whole plan | Plan `base` to the last `candidate` |
| `off` | None | None |

- `PLAN.md` gets the phase line `**Scope:** big | normal`. A phase is big for security, architecture, a public interface, data, migration, concurrency, or cross-component work. The user confirms the marks with the plan.
- A phase that the strategy skips has an empty `quality_status`, no debt, and a `summary` that names the strategy.
- `off` keeps its current rule: `PASS_WITH_DEBT`, debt "Quality review disabled by the user", owner `user`.
- Under `plan`, each earlier phase gets its `accepted` checkpoint after the specification review and the worker checks. The last open phase stays `reviewing` until the whole-plan review and its review-fix loop end. In a multi-phase wave, the highest phase number closes last.
- A whole-plan fix uses one `FIX:` job on the last phase. Before the job, the claims of that phase get the paths of the accepted findings. After the job, the worker checks of each phase that owns a changed path run again.
- An external whole-plan review passes in `review_of` one job ID for each distinct backend and model, because the limit is 16 IDs.
- The follow-up question warns when no phase is big, because `big` then gives no quality review.

### Advice in brainstorming

1. The Consult step runs after Clarify. The current definition of non-trivial design stays. For routine, low-risk work, ask nothing and record `skipped - routine work`.
2. For non-trivial design, ask: cross-advise, one profile, or no advice. Recommend cross-advise for big scope, security impact, or architecture, else one profile.
3. If the user wants advice, call `list`, show the profiles that map `advise`, and ask for the profile. Cross-advise needs two different profiles. When more than 4 profiles qualify, show all in chat and offer 4 as options.
4. Submit the jobs in separate sessions, `<topic>-advise-<profile>`, so they run at the same time. Give each job the same prompt and no result of the other job.
5. Present the points on which the advisers agree and conflict with the approaches.

### Server: `list`

`profiles` gets the key `agents`: a map from each available profile to its sorted agent names, from the resolved `Config.profiles`. The top-level keys do not change. When the map does not fit the response limit, the server omits it.

## Errors and Edge Cases

| Case | Behavior |
|---|---|
| `/code-review` is missing, fails, or returns no forked agent | `cancel` a job that is still `running`, then use the fallback reviewer. |
| No reviewer is available | Quality `PASS_WITH_DEBT`, debt "Quality not reviewed", owner `user`. Interactive skills ask the user once first. |
| The session ends during `/code-review` | The resume table applies: `cancel` the host job, confirm that the candidate did not change, and review again. |
| The daemon is down when the marked Skill call starts | The hook denies the call, as it does for `Agent`. |
| `/code-review` runs without a marker | The hook does nothing, so direct use by the user does not change. |
| The whole-plan review still has blocking findings after the bounded fix cycle | Interactive: board `BLOCKED`. Autonomous: the existing policy row for remaining findings, no `DONE` status while Quality is `FAIL`. |
| One profile maps `advise` | Offer one profile or no advice. |
| No profile maps `advise`, or the daemon is down | Tell the user once, record the reason in `**Consultation:**`, and continue. |
| `list` returns no `profiles.agents` | Offer `profiles.available`. On `agent_unrouted`, ask for another profile. |

## Migration

- `quality_review` `on` or missing reads as `phase`. `off` and `rigor: planned` read as `off`.
- Under `big`, a phase with no `Scope` line counts as big, so no review is skipped silently.
- No database migration.
- Delete `plugin/agents/reviewer.md`. Update `executors.md`, `plugin/README.md`, and the contract tests that name it.
- Add one bullet for each user-visible change under `## Unreleased` in `CHANGELOG.md`.

## Testing

- `plugin/tests/test-host-job.sh`: a marked `Skill` call opens a job, an unmarked one does not, and a `/code-review` transcript closes the job. The fixture comes from a real run with personal paths removed.
- `plugin/tests/test-contracts.sh`: the reviewer file is absent, and the strategy values, the follow-up row, and the advise questions are pinned.
- Rust: the `list` unit test covers `profiles.agents`, a dropped entry, and the size limit. Golden files `001`, `016`, and `022` get the new key.
- Full checks of AGENTS.md on Windows, and CI on Linux, Windows, and macOS.

## Risks and Open Questions

- **Verified on 2026-12-29 with Claude Code 2.1.358:** `PreToolUse` can rewrite the Skill arguments, and `SubagentStop` fires once at the end of a forked `/code-review` run, at level `low` and at level `high`. `agent_type` is `general-purpose`, so the hook cannot use it to recognize the review.
- **Not documented:** a patch file as the `/code-review` target. Three runs on Claude Code 2.1.358 passed. A later version can change this, and the fallback covers a failure.
- `patch_path` is outside the project, so Claude Code can ask the user for read permission.
- Under `hybrid`, a Claude model reviews the work of a Claude model. Executor `external` keeps a review by another vendor.
- Under `plan`, a defect in an early phase is found after later phases build on it.
- **To check:** `listing.rs` measures the response size without the structured copy that `tools.rs` adds. The new map makes the response larger, so the implementation must measure the size that the server sends.
