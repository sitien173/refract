<!-- refract-shared-version: 5.0.1 -->

# Phase <N> Journal: <phase title>

<!-- Body of a `journal` post. The worker posts one for each implement or `FIX:` job with `refract board post --kind journal`. The Coordinator posts the review sections below in a `review` post. -->

## META

- Plan: docs/plans/<slug>/PLAN.md
- Board: <slug>, phase <N>
- Implementation Profile: <name or default>
- Consultation Profile: <name, default, or n/a>
- Review Profile: <name or default>
- Implementation Job: <Refract job ID or n/a>
- Review Job: <Refract job ID or n/a>
- Started: <ISO timestamp>
- Finished: <ISO timestamp>

## Implementation Response

<!-- The full `# EXTERNAL RESPONSE` block of this job. -->

## Quality Review

<!-- Coordinator `review` post: the independent review response. -->

## Review Result

- Spec Status: PENDING
- Quality Status: PENDING
- Debt: none

## Final Checkpoint

- Phase base checkpoint: <checkpoint ID>
- Phase impl checkpoint: <checkpoint ID or `pending`>
- End commit: <commit SHA, `none`, or `pending`>

Checkpoints keep the review evidence after the plan ends. Refract never deletes
them on its own.
