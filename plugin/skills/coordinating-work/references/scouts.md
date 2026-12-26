# Scout Delegation

This file owns when the Coordinator sends the read-only `refract:scout` sub-agent. The scout runs on Haiku, changes no
files, and reports facts with their sources. Its report is input for a decision, not a phase result: it opens no host
job, binds to no phase, and is no submission.

## Send a scout

Send a scout for work that reads a lot and returns a little, so that your own context stays small:

- Gather context before a decision: files, symbols, call sites, reuse targets, config keys, conventions, and the
  test, lint, and build commands.
- Summarize a long file: a job result at `result_path`, a patch at `patch_path`, a spilled `board_read` file, a
  log, or a saved test output. Run the command yourself and read its exit code yourself.
- Report the state of a plan on resume from `PLAN.md`, `DESIGN.md`, and the `read_first` paths.
- Read the documentation of a library, a CLI, or an API, local or on the web.
- Trace the Git history of a file or a behavior: commits, dates, and reasons.
- Locate the code behind a failing check or a review finding before triage.
- Compare two files, two configs, or two versions of a document.
- Draft a summary, a phase report, or a final report from files that you name.

## Keep the work yourself

- Gate decisions and the quality review, Executor, and session choices.
- Phase validation and the evidence of `verifying-before-completion`.
- Every board, checkpoint, job, and host job call. The scout has no Refract MCP tools.
- Quality review, which needs an independent reviewer.
- Questions to the user.

## Prompt rules

- Give each scout one question, its scope, and exact absolute paths.
- Launch independent scouts in one message so that they run at the same time.
- Keep secrets out of the prompt. Name a secret-bearing file as out of scope.
- Check a scout fact against its source before it decides a gate.
