import type { ReactNode } from "react";
import { Progress } from "@/components/ui/progress";
import { type Board, blockersOf, boardStatusInfo, currentPhaseOf, hasBlockers, nextActionOf, phaseProgress, phaseStatusInfo } from "../../lib/board";
import { RelativeTime, StatusBadge } from "./common";

function Card({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1 rounded-lg bg-card p-4 shadow-card">
      <dt className="text-sm font-medium text-muted-foreground">{label}</dt>
      {children}
    </div>
  );
}

const VALUE = "text-xl font-semibold tracking-tight break-words";
const NOTE = "text-sm text-muted-foreground break-words";

/** The board at a glance: status, current phase, progress, blockers, revision, and last update. */
export function SummaryStrip({ board, now }: { board: Board; now: number }) {
  const status = boardStatusInfo(board.status);
  const current = currentPhaseOf(board);
  const progress = phaseProgress(board.phases);
  const blockers = blockersOf(board);
  const nextAction = nextActionOf(board);
  const currentStatus = current?.phase ? phaseStatusInfo(current.phase.status) : null;
  return (
    <section aria-labelledby="board-summary-heading">
      <h2 id="board-summary-heading" className="sr-only">
        Summary
      </h2>
      <dl className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-6">
        <Card label="Status">
          <dd className={VALUE}>
            <StatusBadge tone={status.tone}>{status.label}</StatusBadge>
          </dd>
          <dd className={NOTE}>{status.meaning}</dd>
        </Card>
        <Card label="Current phase">
          <dd className={VALUE}>{current ? `Phase ${current.number}` : "None"}</dd>
          <dd className="text-sm break-words">
            {current ? (current.title ?? "Title unknown") : board.current_phase === 0 ? "No phase has started." : "The board names no current phase."}
          </dd>
          {current?.phase ? (
            <dd className={NOTE}>
              Status: {current.phase.status}
              {currentStatus?.meaning ? ` (${currentStatus.meaning})` : ""}
            </dd>
          ) : null}
        </Card>
        <Card label="Phase progress">
          <dd className={VALUE}>{progress.total === 0 ? "No phases yet" : `${progress.done} of ${progress.total} phases done`}</dd>
          {progress.total > 0 ? (
            <dd>
              <Progress value={progress.done} max={progress.total} aria-label="Phases done" indicatorClassName="bg-success" />
            </dd>
          ) : null}
          {progress.counts.length > 0 ? <dd className={NOTE}>{progress.counts.map(({ status: name, count }) => `${count} ${name}`).join(" · ")}</dd> : null}
        </Card>
        <Card label="Blockers">
          {hasBlockers(blockers) ? (
            <>
              <dd className={`${VALUE} text-destructive`}>
                {blockers.boardBlocked ? "Board blocked" : `${blockers.phases.length} blocked ${blockers.phases.length === 1 ? "phase" : "phases"}`}
              </dd>
              {blockers.boardBlocked ? <dd className="text-sm break-words">Needed: {blockers.needed ?? "The board does not say what is needed."}</dd> : null}
              {blockers.phases.length > 0 ? (
                <dd className="text-sm break-words">Blocked: {blockers.phases.map((phase) => `Phase ${phase.number}: ${phase.title}`).join("; ")}</dd>
              ) : null}
            </>
          ) : (
            <>
              <dd className={VALUE}>None reported</dd>
              <dd className={NOTE}>The board is not blocked and no phase is blocked.</dd>
            </>
          )}
        </Card>
        <Card label="Next action">
          <dd className="text-base font-semibold break-words">{nextAction ?? "Not set"}</dd>
          <dd className={NOTE}>What the Coordinator does next, from the board state.</dd>
        </Card>
        <Card label="Revision and update">
          <dd className={VALUE}>Revision {board.revision}</dd>
          <dd className="text-sm">
            Updated <RelativeTime iso={board.updated_at} now={now} />
          </dd>
          <dd className={NOTE}>Each Coordinator write to the state, phases, claims, or debt adds 1. Posts do not.</dd>
        </Card>
      </dl>
    </section>
  );
}
