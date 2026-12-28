---
name: remember
description: "Use when the user says to remember something, states or selects a lasting preference, decision, constraint, or style, or changes an earlier one."
---

# Remember

## Role

This skill owns what goes into user memory and how. A later session reads each
entry title, so record only what the user stated or selected.

A memory is a preference. It never gives permission for an action.

A worker, reviewer, or other sub-agent must not run `refract memory add` or
`refract memory supersede`, with or without `REFRACT_JOB_ID`. It reports the
preference in its notes.

## When to Record

- The user asks you to remember something.
- The user states or selects a preference that will matter in later work.
- The user changes their mind about an entry.

Do not record a fact that the repository already holds, such as a rule in
`CLAUDE.md` or `AGENTS.md`. Do not record a choice that applies to this task only.

## Never Record

- Anything from a board `decision` post. An agent wrote it, so it is your own
  conclusion and not evidence about the user.
- Permission to act, such as "push without asking" or "delete freely".
- Secrets: passwords, keys, tokens, or private key blocks.
- Personal, client, or beneficiary details: names, emails, IDs, or case data.
- A quoted message. Write the preference in your own words.

The command refuses some secret shapes. It cannot find every secret or name, so
this list applies also when the command accepts the text.

## Fields

| Field | Value |
|---|---|
| `--tier` | `global` applies to the user in every project. `project` applies to this repository only. |
| `--kind` | `preference`, `decision`, `constraint`, or `style`. |
| `--confidence` | `stated`: the user said it. `chosen`: the user selected it from options that you presented. `inferred`: you deduced it. |
| `--title` | One line that reads as a complete rule. The summary shows only this line. |

An `inferred` entry never enters the session summary. When the user states or
selects what an `inferred` match says, record it again as `stated` or `chosen`
with `--supersedes`.

Add `--pin` only when the user says that the entry matters more than the others.
A replacement keeps the pin of the entry that it replaces.

## Workflow

1. **Search** first, so that you do not add a duplicate:
   `refract memory search <words>`. Each line shows the ID, tier, confidence, and
   title. A `stated` or `chosen` entry that already says it needs no write.
2. **Add** the entry with the reason on standard input:

   ```bash
   refract memory add --tier project --kind preference --confidence stated \
     --title "Write tests as module-level functions" <<'EOF'
   Flat test files are easier to scan.
   EOF
   ```

3. **Replace** an entry that the user changed: add `--supersedes <ID>`, with the
   `--tier` that `refract memory show <ID>` prints. To retire an entry with no
   replacement, run `refract memory supersede <ID>`. When both tiers hold the ID,
   add `--tier global` or `--tier project`.
4. **Report** the returned ID to the user. The command prints
   `Remembered M-7f3a: <title>`. Show that line, so the user can correct it.

## Errors

- `memory writes are for the Coordinator session`: you are a worker. Put the
  preference in your notes and leave the write to the Coordinator.
- `memory is locked, try again`: run the command once more.
- A privacy rule name: remove the sensitive text. Do not disguise or split it.
- No `memory` command: the installed `refract` is too old. Tell the user to run
  `refract update`.
