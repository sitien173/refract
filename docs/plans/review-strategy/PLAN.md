# Review Strategy Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `review-strategy`
**Commit:** `feat(plugin): add review strategies, host code review, and explicit advice`

## Outcome & Scope

The plugin has no `refract:reviewer` sub-agent. Executor `hybrid` reviews with `/code-review` in a host job. The user selects the review strategy `phase`, `big`, `plan`, or `off`. `brainstorming` asks before it submits `advise` jobs, and `list` returns the agents of each profile.

Preserved: specification review and worker checks for each phase, no commit during a plan, optional Git, readable old boards, the database schema, the host job role `review`, and the `PASS_WITH_DEBT` limit for a phase that the Coordinator implemented itself.

Out of scope: jobs with a board but no phase, a Git snapshot range for reviews, profile descriptions, dashboard source changes, and `docs/plans/` of older plans.

## Baseline Evidence

Run on 2026-12-29 at `d20cc44`, on Windows:

- `cargo build --manifest-path server-rs/Cargo.toml`: exit 0
- `plugin/tests/run.sh`: exit 0, 78 pane tests pass
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`: exit 0
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`: exit 0
- `cargo test --manifest-path server-rs/Cargo.toml`: exit 0
- `cd server && uv run ruff check tests`: exit 0
- `cd server && uv run pytest -n auto -q`: exit 0, 720 passed, 1 skipped

### Phase 1: A marked /code-review call runs as a host job

**Phase Request:** Extend the host job hook so that a Skill call of `code-review` with a Refract marker opens a host job, and the end of that review closes the job with the review text as the result.
**Goal:** The hook opens and closes a host job for `/code-review`.
**Scope:** big
**Depends on:** none
**Invariants & Boundaries:** The behavior for `Agent` and `SendMessage` calls does not change, including the ERP and `# CODE QUALITY REVIEW` rules. The hook prints no token, approves nothing, and always exits 0. No server change. Keep the hook portable across Linux, Windows, and macOS.
**Files:**
- Modify: `plugin/hooks/refract-host-job.py`
- Modify: `plugin/hooks/hooks.json`
- Modify: `plugin/tests/test-host-job.sh`
- Modify: `plugin/tests/pane-map.test.ts`
- Create: `plugin/tests/fixtures/host-job/pre-skill.json`
- Create: `plugin/tests/fixtures/host-job/code-review-stop.json`
- Create: `plugin/tests/fixtures/host-job/code-review.jsonl`
**Interfaces:**
- Creates: marker use in a Skill call: `tool_input = {"skill": "code-review", "args": "<flags and target>\n[refract-job plan=<slug> phase=<N> role=review]\n<more target text>"}`
- Creates: replacement text `Refract job ID: <id> (code-review)`
- Creates: host job agent name `code-review`, role `review`
**Tasks:**
1. Add the fixtures with example IDs, example model names, and no personal path. Use these shapes, recorded from Claude Code 2.1.358. `PreToolUse` has `tool_name: "Skill"` and the `tool_input` above. `SubagentStop` has `agent_type: "general-purpose"`, `agent_transcript_path`, and `last_assistant_message`. In the transcript, the first user entry has `isMeta: true`, `parentUuid: null`, no `origin`, and string content such as `Review target: \`<args with each newline replaced by one space>\``. A later user entry with `isMeta: true` can follow.
2. Write failing tests in `test-host-job.sh`: a marked call opens a job with role `review` and agent `code-review` and rewrites `args`; an unmarked `code-review` call and a marked call of another skill give no output; `role=worker` in a Skill call is denied; two markers are denied; a stopped daemon denies the call; a plain text report and a JSON findings report each close the job as `succeeded` with the full text; an empty final message leaves the job `running`; a `/code-review` transcript with no job ID does nothing.
3. Implement: match `Agent|SendMessage|Skill` in `hooks.json`; map `Skill` to the field `args` only when `skill` is `code-review`; in `read_transcript`, search the first user entry for `Refract job ID: <uuid> (code-review)` anywhere in its text, also when it has `isMeta`; for such a job, skip `has_report` and require a non-empty reply. Update the module docstring.
4. Add `code-review` to the names in `pane-map.test.ts` that map to the Review station.
**Acceptance Criteria:**
- Each case of task 2 passes against the debug build of the server.
- The closed job has the review text as its board `result` post, and the phase row has its ID as `review_job`.
- All host job tests that existed before pass with no change to their expectations.
**Reviewer Checklist:**
- The inline job ID match applies only to the first user entry and only with the `(code-review)` suffix, so quoted text cannot close another job.
- An unmarked `/code-review` that the user starts is not changed, delayed with a network call, or denied.
- No fixture holds a personal path, a real session ID, or a user name.
**Worker Checks:**
- `bash plugin/tests/test-host-job.sh`
- `claude plugin test plugin`

### Phase 2: list returns the agents of each profile

**Phase Request:** Add `profiles.agents` to the result of the MCP tool `list`, so that a client can offer only the profiles that map a given agent.
**Goal:** `list` gives the agent names of each available profile.
**Scope:** big
**Depends on:** none
**Invariants & Boundaries:** The top-level keys `active`, `recent`, `agents`, and `profiles`, and the existing keys of `profiles`, do not change. No config or schema change. The tool description text does not change.
**Files:**
- Modify: `server-rs/crates/refract/src/api/mcp/listing.rs`
- Modify: `server/tests/golden/responses/001_list_empty.json`
- Modify: `server/tests/golden/responses/016_list_active.json`
- Modify: `server/tests/golden/responses/022_list_all.json`
- Modify: `server/README.md`
**Interfaces:**
- Creates: `profiles.agents`: an object from each name in `profiles.available` to its sorted array of agent names, for example `{"openai": ["advise", "review", "worker"]}`
**Tasks:**
1. Write failing unit tests in `listing.rs`: the map lists each available profile with sorted agents; an entry that the config loader dropped is absent; a map that does not fit the response limit is omitted while `default`, `available`, and `issues` stay.
2. Build the map in `profiles_payload` from the resolved `catalog.profiles`. Keep the map before issues when both do not fit. Omit the map only when it does not fit with zero issues.
3. `profiles_payload` measures with `structured=false`, but `list_jobs` in `tools.rs` renders with `structured=true`. Prove with a test whether a payload that passes the measure can fail to render. If it can, measure with the flag that the render uses, and update the existing size test.
4. Update the 3 golden files and the `list` paragraph of `server/README.md`.
**Acceptance Criteria:**
- `list` returns `profiles.agents` in its text and in its structured content.
- A catalog with 500 profile issues still renders, with `issues_omitted`.
- Only the key `agents` inside `profiles` is new in the golden files.
**Reviewer Checklist:**
- The map uses resolved profiles, so inherited agents are present.
- The size measure equals the size that the server sends.
**Worker Checks:**
- `cargo build --manifest-path server-rs/Cargo.toml`
- `cargo test --manifest-path server-rs/Cargo.toml -p refract listing`
- `cd server && uv run pytest -q tests/golden tests/test_mcp_schema_contract.py tests/contract/test_submit.py`

### Phase 3: The review gate uses /code-review, and the reviewer sub-agent is gone

**Phase Request:** Remove `refract:reviewer`. Change the review gate so that Executor `hybrid` reviews with `/code-review` in a host job, and Executor `external` reviews with a Refract `review` job. Each is the fallback of the other.
**Goal:** The skills describe one exact procedure for a host review, and no shipped file names `refract:reviewer`.
**Scope:** big
**Depends on:** Phase 1
**Invariants & Boundaries:** Triage, the review-fix loop, the status table, and the disabled review keep their rules. Advise work stays an external Refract job under both Executors. Do not change the strategy values here. `board.md`, `follow-up.md`, and `writing-plans` belong to Phase 4.
**Files:**
- Delete: `plugin/agents/reviewer.md`
- Create: `plugin/skills/coordinating-work/references/host-review.md`
- Modify: `plugin/skills/coordinating-work/SKILL.md`
- Modify: `plugin/skills/coordinating-work/references/executors.md`
- Modify: `plugin/skills/coordinating-work/references/review.md`
- Modify: `plugin/skills/coordinating-work/references/review-findings.md`
- Modify: `plugin/skills/coordinating-work/references/tool-contract.md`
- Modify: `plugin/skills/coordinating-work/references/worker-session.md`
- Modify: `plugin/tests/test-contracts.sh`
**Interfaces:**
- Uses: the Skill marker call and the agent name `code-review` from Phase 1
- Creates: `references/host-review.md`, which Phase 4 links
**Tasks:**
1. Change `test-contracts.sh` first: assert that `agents/reviewer.md` does not exist and that no file under `plugin/` outside `tests/` holds `refract:reviewer`. Replace the reviewer pins with pins for the new fallback sentences. Pin the main rules of `host-review.md` and cap it at 90 lines.
2. Write `host-review.md`: set the phase `reviewing`; call the Skill tool with `code-review` and `args` made of `--include-nits`, the target text, and the marker on its own middle line; the target text names `patch_path`, the acceptance criteria, the check results, and the rules of `review-findings.md`, forbids other changes and edits, and holds no implementation conversation. Forbid `--fix`, `--comment`, `ultra`, and an effort level. State that Claude Code can ask for read permission, because `patch_path` is outside the project. Read the reply with `wait`, confirm an empty diff against the reviewed candidate, and accept a report as text or as JSON. `important` enters triage as `blocking`, `nit` as `non-blocking`, and `pre-existing` as out of scope.
3. Write the failure rules there: when the skill is missing, fails, or returns no forked agent, `cancel` a job that is still `running` and use the fallback reviewer. After a session resume, `cancel` the job, confirm that the candidate did not change, and review again.
4. Update `executors.md` (values, fallback, running jobs, independence, resume, waves), `review.md`, `review-findings.md`, `tool-contract.md`, and Gate 3 of `SKILL.md`. With no reviewer at all, Quality is `PASS_WITH_DEBT` with debt "Quality not reviewed", owner `user`. A `/code-review` run in a separate context on a phase that a host agent implemented can reach `PASS`.
**Acceptance Criteria:**
- `grep -rn "refract:reviewer" plugin --include=*.md --exclude-dir=tests` finds a match only in `plugin/README.md`, which Phase 5 updates, and the contract test lists that one exception until then.
- Each Executor has one first reviewer and one fallback, stated once in `executors.md`.
- The skill line caps pass.
**Reviewer Checklist:**
- No rule tells the Coordinator to post a copy of the review, because the server stores the `result` post.
- The re-review of a fix delta uses the same reviewer rules as the first review.
- No text claims that `/code-review` applies `review_of`.
**Worker Checks:**
- `bash plugin/tests/test-contracts.sh`

### Phase 4: The user selects a review strategy

**Phase Request:** Add the strategies `phase`, `big`, `plan`, and `off` to the board key `quality_review`, the plan template, the plan follow-up, and the execution skills.
**Goal:** Each strategy has an exact procedure from plan to consolidation.
**Scope:** big
**Depends on:** Phase 3
**Invariants & Boundaries:** Specification review and worker checks run for each phase under every strategy. `off` keeps its debt rule. No server change. The follow-up stays one `AskUserQuestion` call with 4 questions.
**Files:**
- Create: `plugin/skills/coordinating-work/references/review-strategies.md`
- Modify: `plugin/skills/coordinating-work/SKILL.md`
- Modify: `plugin/skills/coordinating-work/references/board.md`
- Modify: `plugin/skills/coordinating-work/references/review.md`
- Modify: `plugin/skills/coordinating-work/references/checkpoints.md`
- Modify: `plugin/skills/coordinating-work/references/waves.md`
- Modify: `plugin/skills/writing-plans/SKILL.md`
- Modify: `plugin/skills/writing-plans/references/follow-up.md`
- Modify: `plugin/skills/writing-plans/references/plan-checks.md`
- Modify: `plugin/skills/executing-plans/SKILL.md`
- Modify: `plugin/skills/executing-plans-autonomously/SKILL.md`
- Modify: `plugin/tests/test-contracts.sh`
**Interfaces:**
- Uses: `references/host-review.md` from Phase 3
- Creates: board state `"quality_review": "phase | big | plan | off"`
- Creates: plan phase line `**Scope:** big | normal`
**Tasks:**
1. Change the pins in `test-contracts.sh` first: the board key values, the reading of old values, the follow-up row, the `Scope` line, and the main rules and a 90-line cap for `review-strategies.md`.
2. Write `review-strategies.md` with the strategy table of the design. For a skipped phase: empty `quality_status`, no debt, and a `summary` that names the strategy. For `plan`: earlier phases get `accepted` after specification review and worker checks. Before a phase closes, check whether another phase can still run. If none can, this phase is the last open phase: it stays `reviewing`, and the review range is plan `base` to its last `candidate`, with `paths` limited to the `Files` of all phases. One `FIX:` job runs on this phase after its claims get the paths of the accepted findings. Then the worker checks of each phase that owns a changed path run again. In a multi-phase wave, the highest phase number closes last. An external review passes in `review_of` one job ID for each distinct backend and model.
3. Update `board.md`: the default is `phase`; `on` or a missing key reads as `phase`; `off` and `rigor: planned` read as `off`. Under `big`, a phase with no `Scope` line counts as big.
4. Update the plan template and checks with the `Scope` line and its 7 criteria: security, architecture, public interface, data, migration, concurrency, and cross-component work. Update the follow-up row to the options `phase`, `big`, `plan`, `off`, with the default `phase`, and warn when no phase is big. Update the execution skills, the consolidation, and the autonomous policy: Quality `FAIL` on the whole-plan review gives no `DONE` status.
**Acceptance Criteria:**
- Each strategy names its reviewed phases, its range, its status values, and its failure result.
- An old board with `quality_review` `on`, `off`, or no key has one defined strategy.
- The Gate 1 `# ROUTE` block shows the strategy.
- The skill line caps pass.
**Reviewer Checklist:**
- Under `plan`, consolidation cannot start before the whole-plan review ends.
- Under `plan`, a resumed session finds the pending review from the phase status and `next_action`.
- A dependent phase does not wait for a quality review that its strategy skips.
**Worker Checks:**
- `bash plugin/tests/test-contracts.sh`

### Phase 5: Brainstorming asks for advice, and the docs match

**Phase Request:** Make advice in `brainstorming` a user decision with profile selection and cross-advise, and update the user documentation for the whole change.
**Goal:** No `advise` job starts without a user answer, and the docs describe the shipped behavior.
**Scope:** normal
**Depends on:** Phase 2, Phase 4
**Invariants & Boundaries:** Design needs no daemon. The definition of non-trivial design does not change. Line 1 of `README.md` and the version lines stay intact.
**Files:**
- Modify: `plugin/skills/brainstorming/SKILL.md`
- Create: `plugin/skills/brainstorming/references/advice.md`
- Modify: `plugin/skills/coordinating-work/references/tool-contract.md`
- Modify: `plugin/README.md`
- Modify: `README.md`
- Modify: `CHANGELOG.md`
- Modify: `plugin/tests/test-contracts.sh`
**Interfaces:**
- Uses: `profiles.agents` from Phase 2
- Uses: the strategy values from Phase 4 and the fallback order from Phase 3
**Tasks:**
1. Change `test-contracts.sh` first: pin the advice question, the profile question, the cross-advise rule, and the skip record. Remove the `plugin/README.md` exception of Phase 3.
2. Write the Consult step and `advice.md`: for routine work, ask nothing and record `skipped - routine work`. For non-trivial design, ask for cross-advise, one profile, or no advice. Recommend cross-advise for big scope, security impact, or architecture, else one profile. Then call `list`, show the profiles whose `profiles.agents` entry holds `advise`, and ask for the profile. Cross-advise needs two different profiles, uses the same prompt, and uses the sessions `<topic>-advise-<profile>`. Present where the advisers agree and conflict.
3. Write the edge cases: more than 4 profiles, one profile, no profile, a stopped daemon, a `list` result with no `profiles.agents`, and `agent_unrouted`.
4. Update `tool-contract.md`, `plugin/README.md` with its layout line, and `README.md` where it describes review or advice. Add one bullet for each user-visible change under `## Unreleased`: the removed sub-agent, the `/code-review` gate, the strategies, the advice questions, and `profiles.agents`.
**Acceptance Criteria:**
- `grep -rn "refract:reviewer" plugin README.md server/README.md --exclude-dir=tests` finds nothing.
- `brainstorming/SKILL.md` holds no instruction that submits an `advise` job without a user answer.
- The changelog names each user-visible change.
**Reviewer Checklist:**
- The docs state that `hybrid` review now uses a Claude model, and that `external` can use another vendor.
- The questions follow the 2 to 4 option limit of `using-refract`.
**Worker Checks:**
- `bash plugin/tests/test-contracts.sh`

**Final Checks:**
- `cargo build --manifest-path server-rs/Cargo.toml`
- `plugin/tests/run.sh`
- `cargo fmt --manifest-path server-rs/Cargo.toml --check`
- `cargo clippy --manifest-path server-rs/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path server-rs/Cargo.toml`
- `cd server && uv run ruff check tests`
- `cd server && uv run pytest -n auto -q`
