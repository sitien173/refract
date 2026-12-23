# Checkpoints

This file owns checkpoint captures, review ranges, restores, and the end of a
plan. A checkpoint is a snapshot of the project files that Refract stores in
`REFRACT_HOME`. A capture or a diff never changes the project files or Git.

## Labels

Capture with `checkpoint(path, slug, op="capture", label=..., phase=...)`. It
returns `{checkpoint}` with `id`, `files`, `bytes`, and `excluded`, the count
of skipped secret and excluded paths.

| Label | Phase | Moment |
|---|---|---|
| `base` | none | Plan start, before the first job |
| `base` | N | Before the implement job of phase N |
| `candidate` | N | After each implement or `FIX:` job of phase N, and before each `FIX:` job |
| `accepted` | N | The last candidate that passed phase validation and review |
| `handoff` | N | The claimed paths of phase N in its workspace, written by the server at `refract board handoff` and at the end of a succeeded worker job |
| `wave-base` | none | Once before the jobs of a multi-phase wave |
| `wave-end` | none | After every job of the wave is terminal |
| `pre-restore` | N or none | The server captures it before each restore |
| `final` | none | At consolidation, after the final phase closes |

Record the phase `base` and `accepted` IDs on the phase row as `base_checkpoint`
and `impl_checkpoint` with `board_write op=phase`. `board_read` lists every
checkpoint with its label and phase.

On `checkpoint_too_large`, the message names the largest directories. Set the
board `BLOCKED` and ask the user to add `[checkpoint] exclude` patterns to
`<repo>/.refract/config.toml`. The user edits that file by hand.

## Review ranges

`checkpoint(op="diff", base=<id>, target=<id>, paths=[...])` returns
`{changed, unclaimed, patch_path, note}`. Each `changed` row names the phase
whose claim covers the path, or null. `unclaimed` lists the changed paths
outside every claim. `patch_path` is a unified diff file for the reviewer.
`note` says when excluded or secret paths were left out, and counts the paths
that `patch_exclude` left out of the patch text.

A path that matches `[checkpoint] patch_exclude` stays in `changed` with
`patch_excluded: true` and keeps its claim attribution. It stays in
`unclaimed` when no claim covers it. The patch holds one line for it, `Generated
file a/<path> and b/<path> differ`, and no text. Judge such a path by its
declared check, such as `pnpm run check:bundle`, not by its text. The user sets
`patch_exclude` by hand in `<repo>/.refract/config.toml`. A pattern that
matches a hand-written source file hides its text from the reviewer: report that
file to the user.

| Range | Base | Target | `paths` |
|---|---|---|---|
| Active phase | Phase `base` | Latest `candidate` | None |
| Fix delta | `candidate` before the `FIX:` job | `candidate` after it | Phase claims |
| Closed phase | Phase `base` | Phase `accepted` | None |
| Wave phase | `wave-base` | Latest capture | Claims of that phase |
| Workspace phase | Phase `base` | Latest `candidate` captured with `source=workspace` | None |
| Whole plan | Plan `base` | `final` | None |

Changes that existed before `base` are in `base`, so the diff leaves them out.
A diff shows every change between its two captures, also a user edit made
while a job ran. Ask the user about a changed path that the ERP
`FILES MODIFIED` does not list.

## Restore

`checkpoint(op="restore", target=<id>, expected=<id>, paths=[...])` makes the
paths match `target`. Restore is the only Refract write to the project files.

- The server refuses while a checkout job is queued or running. A job in a phase workspace does not block it, but a phase job blocks until its workspace is built.
- The server refuses unless each path matches `expected` now, and lists the
  paths that do not. Do not widen the paths or force the restore. Ask the user.
- The server captures `pre-restore` first and returns `{pre_restore, written}`.
- The server refuses a file above `max_file_bytes`, because it stored only
  the hash of that file.

Restore only a failed wave phase per [waves.md](waves.md#failed-wave-phase), to
integrate an `accepted` workspace phase per [workspaces.md](workspaces.md#procedure), or
on a user request. Record each restore in a `decision` post with both
checkpoint IDs.

## Workspaces

On a `workspaces` board, `op=capture` takes `source`: `checkout` (the default) or
`workspace`, which captures the workspace of `phase`. Each source root has its own
stat cache. `op=pull` takes `phase`, the consumer, and `from_phase`, a dependency of
`phase`. It writes the claimed paths of the latest `handoff` of `from_phase` into the
workspace of `phase`, deletes the paths that the handoff removed, records the pull, and
returns `{pull, written}`. A pull writes only under `REFRACT_HOME`. `board_read` lists
each pull that a newer handoff made stale in `stale_pulls`.

## Consolidation

After every phase has its `accepted` checkpoint:

1. Confirm that no project job is queued or running.
2. Confirm that every phase row has `base_checkpoint` and `impl_checkpoint`.
3. Capture `final`.
4. Invoke `verifying-before-completion` on the current files. Completion
   requires every final verification check to pass.
5. Make the end commit only when the project is a Git repository and the
   `PLAN.md` header `**Commit:**` names a message, not `none`:
   1. Ask the user once whether to make the commit.
   2. Stage only the paths that changed between plan `base` and `final`, plus
      `docs/plans/<slug>/` unless Git ignores it: `git add -- <paths>`.
   3. When a staged path is in `base_dirty`, list it and ask the user first,
      because it holds changes from before the plan.
   4. Run `git commit -m "<message>"` and record the SHA in a `decision` post.
6. Write board status `DONE` with `next_action: "None"`.

Make no phase commit, branch, ref, or history rewrite.
The end commit is the only Git write of a plan. Without Git, or with
`**Commit:** none`, the files stay uncommitted for the user.

## Retention

Refract never deletes a board or a checkpoint on its own. Old plan folders in
`docs/plans/` stay as archive.
