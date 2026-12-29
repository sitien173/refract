# Advice

This file owns the Consult step of `brainstorming`. Advise work is an external Refract job under both Executors.

## When to ask

For routine, low-risk work, ask nothing and record `skipped - routine work`. For non-trivial design, as
`brainstorming` defines it, ask before any `advise` job.

## Questions

Ask each question per the [Questions](../../using-refract/SKILL.md#questions) rule. Each question has two to four
options, with the recommended one first and labeled `(Recommended)`.

1. Call `list(path)`. The profiles that qualify are those whose `profiles.agents` entry holds `advise`.
2. Ask with these options: cross-advise, one profile, or no advice. Recommend cross-advise for big scope,
   security impact, or architecture, else one profile. Offer cross-advise only when two profiles qualify.
3. For no advice, record `skipped - user declined` and go to the approaches.
4. Else ask "Which profile gives the advice?" with the profiles that qualify. Cross-advise needs two different profiles.
   Ask for both with one multi-select question, and ask again when the answer does not name two.

## Jobs

- Submit one `advise` job for each selected profile, in the session `<topic>-advise-<profile>`. Separate sessions
  let the jobs run at the same time.
- Give each job the same prompt, and no result of the other job.
- Follow [tool-contract.md](../../coordinating-work/references/tool-contract.md) to submit and wait.

## Result

Present the points on which the advisers agree and the points on which they conflict, with the approaches.
Record a one-line outcome in `**Consultation:**`.

## Edge cases

| Case | Action |
|---|---|
| More than 4 profiles qualify | Show all in chat, and offer 4 as options. |
| One profile qualifies | Ask with that profile or no advice. Offer no cross-advise. |
| No profile qualifies, or the daemon is down | Tell the user once, record the reason in `**Consultation:**`, and continue. |
| `list` returns no `profiles.agents` | Offer `profiles.available`. |
| `agent_unrouted` | Ask for another profile. |
| A job fails | Continue with the other results, and record the failure. |
