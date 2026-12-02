# Writing Agents

Write an agent when a task needs a worker role that the starter agents do not give. The starter agents are `worker-implement`, `code-review`, `adviser`, and `general`. Call `list` first and reuse an agent that fits.

## Steps

1. Choose a `name`. Use lowercase letters, digits, and hyphens. Do not use `implement`, `review`, `consult`, or `other`.
2. Write `description` as one line that says what the agent does.
3. Choose `rules`. Omit it for all rules. Pass `[]` for none. Pass names to select rules.
4. Choose `fallback` only when another agent can do the same work. It names one other agent. Refract follows one level only.
5. Write the body. Keep the body and its rules at or below 24,000 bytes.
6. Save the body to a UTF-8 file in the temporary directory. Pass the absolute path as `body_path`. Use `body` only for a short text.
7. Call `agent` with `action=add`. Use `scope=project` only when the agent belongs to this repository.
8. Map the agent in a profile with `profile` `edit`, or rely on its `fallback`. An agent with no route returns `agent_unrouted`.
9. Call `agent` with `action=get` and read `rules_in_effect`.

## Body style

Write the body in ASD-STE100 style. The worker reads it with no chance to ask you.

- Write one instruction in each sentence. Use 20 words or fewer.
- Use the imperative and active voice. Name the actor.
- Write each condition before its action: "If X, do Y."
- Use one term for one thing. Do not use synonyms.
- State the output format and the stop condition.
- Do not write a credential, a token, or a personal detail.

## Fallback

The job keeps the name of the agent that you pass to `submit`. The worker gets the text of that agent. Only the route comes from the `fallback` agent. Do not set a fallback that needs different rules or different text.

## Delete

`delete` returns `in_use` while a profile key or another agent's `fallback` names the agent. Remove each reference first.
