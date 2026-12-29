import type { BoardJob } from "../../api";
import { type Board, blockersOf, boardStatusInfo, currentPhaseOf, nextActionOf, phaseProgress, phaseStatusInfo, phaseStatusText } from "../../lib/board";
import { RelativeTime, StatusBadge } from "./common";

export type JobCounts = { running: number; queued: number };

/** The board's running and queued jobs, or null when the server lists none, so the counts are unknown. */
export function jobCounts(jobs: readonly BoardJob[] | null | undefined): JobCounts | null {
  if (!jobs) return null;
  return { running: jobs.filter((job) => job.state === "running").length, queued: jobs.filter((job) => job.state === "queued").length };
}

/** The status meaning of a phase; without job counts the dashboard cannot say that no job runs. */
export const phaseMeaning = (status: string, counts: JobCounts | null) => (counts ? phaseStatusText(status, counts) : (phaseStatusInfo(status).meaning ?? ""));

/** The board at a glance in one status line, and what happens next in a second line. */
export function SummaryStrip({ board, jobs, now }: { board: Board; jobs: BoardJob[] | null | undefined; now: number }) {
  const status = boardStatusInfo(board.status);
  const current = currentPhaseOf(board);
  const progress = phaseProgress(board.phases);
  const blockers = blockersOf(board);
  const counts = jobCounts(jobs);
  const meaning = current?.phase ? phaseMeaning(current.phase.status, counts) : "";
  const currentText = current
    ? `Phase ${current.number}: ${current.title ?? "Title unknown"}${current.phase ? ` (${meaning || current.phase.status})` : ""}`
    : board.current_phase === 0
      ? "No phase has started."
      : "The board names no current phase.";
  return (
    <section aria-labelledby="board-summary-heading" className="flex min-w-0 flex-col gap-1 text-sm">
      <h2 id="board-summary-heading" className="sr-only">
        Summary
      </h2>
      <p className="flex flex-wrap items-center gap-x-3 gap-y-1 break-words">
        <StatusBadge tone={status.tone}>{status.label}</StatusBadge>
        <span className="text-muted-foreground">{status.meaning}</span>
        <span className="min-w-0">{currentText}</span>
        <span>{progress.total === 0 ? "No phases yet" : `${progress.done} of ${progress.total} phases done`}</span>
        {progress.counts.length > 0 ? <span className="text-muted-foreground">{progress.counts.map(({ status: name, count }) => `${count} ${name}`).join(" · ")}</span> : null}
        {jobs && counts ? (
          <span className="text-muted-foreground">
            {counts.running} running · {counts.queued} queued · {jobs.length - counts.running - counts.queued} finished
          </span>
        ) : null}
        {blockers.phases.length > 0 ? (
          <span className="min-w-0 font-medium text-destructive">Blocked: {blockers.phases.map((phase) => `Phase ${phase.number}: ${phase.title}`).join("; ")}</span>
        ) : null}
        <span className="text-muted-foreground">
          Revision {board.revision} · Updated <RelativeTime iso={board.updated_at} now={now} />
        </span>
      </p>
      <p className="break-words">
        <span className={blockers.boardBlocked ? "font-semibold text-destructive" : "font-semibold"}>{blockers.boardBlocked ? "Needed: " : "Next action: "}</span>
        {nextActionOf(board) ?? (blockers.boardBlocked ? "The board does not say what is needed." : "Not set")}
      </p>
    </section>
  );
}
