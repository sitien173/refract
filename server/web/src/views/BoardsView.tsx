import { type MouseEvent, useState } from "react";
import type { BoardDetail, BoardDiff } from "../api";
import { defaultPhaseOf } from "../lib/board";
import { ActivityFeed } from "./board/ActivityFeed";
import { Alert, HEADING, InAppLink, SECTION, useNow } from "./board/common";
import { type DiffRange, DiffSection } from "./board/DiffSection";
import { PhaseJournalSection } from "./board/PhaseJournal";
import { BoardJobList, PhaseDetail, PhaseTimeline } from "./board/PhaseTimeline";
import { jobCounts, SummaryStrip } from "./board/SummaryStrip";

export type { DiffRange };

export type BoardsViewProps = {
  detail: BoardDetail | null;
  detailLoading?: boolean;
  detailError?: string | null;
  diff: BoardDiff | null;
  diffLoading?: boolean;
  diffError?: string | null;
  onDiff: (range: DiffRange) => void;
  onNavigate: (path: string) => void;
};

const BACK_PATH = "/dashboard/";

const SECTIONS = [
  { id: "board-phases", label: "Phases" },
  { id: "board-activity", label: "Activity" },
  { id: "board-diff", label: "Checkpoints and diff" },
] as const;

/** Moves to a section without changing the URL, which the app router owns. */
function jumpTo(e: MouseEvent<HTMLAnchorElement>, id: string) {
  const target = document.getElementById(id);
  if (!target) return;
  e.preventDefault();
  target.scrollIntoView({ block: "start" });
  target.focus({ preventScroll: true });
}

function BoardPage({ detail, detailLoading, detailError, diff, diffLoading, diffError, onDiff, onNavigate }: BoardsViewProps) {
  const now = useNow();
  const [pickedPhase, setPickedPhase] = useState<number | null>(null);
  const [selectedPost, setSelectedPost] = useState<number | null>(null);
  const back = (
    <InAppLink href={BACK_PATH} onNavigate={onNavigate} className="text-sm font-medium text-primary underline-offset-4 hover:underline">
      Overview
    </InAppLink>
  );
  if (!detail) {
    return (
      <>
        {back}
        <h1 className="text-2xl font-semibold tracking-tight">Board</h1>
        <Alert message={detailError} />
        {detailLoading ? <p className="text-sm text-muted-foreground">Loading board</p> : null}
      </>
    );
  }
  const { board, posts, checkpoints, jobs } = detail;
  // One selection drives the phase list and the detail pane.
  const selected = board.phases.find((phase) => phase.number === pickedPhase) ?? board.phases.find((phase) => phase.number === defaultPhaseOf(board)) ?? null;
  const unphased = jobs?.filter((job) => !board.phases.some((phase) => phase.number === job.phase)) ?? [];
  return (
    <>
      {back}
      <header className="flex flex-col gap-2">
        <h1 className="text-2xl font-semibold tracking-tight break-words">{board.slug}</h1>
        <p className="font-mono text-sm break-all text-muted-foreground">{board.project}</p>
        <nav aria-label="Board sections">
          <ul className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
            {SECTIONS.map((section) => (
              <li key={section.id}>
                <a href={`#${section.id}`} className="font-medium text-primary underline-offset-4 hover:underline" onClick={(e) => jumpTo(e, section.id)}>
                  {section.label}
                </a>
              </li>
            ))}
          </ul>
        </nav>
      </header>
      <Alert message={detailError} />
      <SummaryStrip board={board} jobs={jobs} now={now} />
      <div data-slot="board-panes" className="grid min-w-0 grid-cols-1 gap-6 xl:grid-cols-[320px_minmax(0,1fr)] xl:items-start">
        <PhaseTimeline key={`phases-${board.id}`} board={board} jobs={jobs} selected={selected?.number ?? null} onSelect={setPickedPhase} />
        <div className="flex min-w-0 flex-col gap-6">
          {selected ? <PhaseDetail board={board} phase={selected} jobs={jobs} counts={jobCounts(jobs)} now={now} onNavigate={onNavigate} /> : null}
          {selected ? <PhaseJournalSection boardId={board.id} phase={selected.number} showJobs={!jobs} /> : null}
          {unphased.length > 0 ? (
            <div className={SECTION}>
              <h2 className={HEADING}>Jobs without a phase</h2>
              <BoardJobList label="Jobs without a phase" board={board} jobs={unphased} now={now} onNavigate={onNavigate} />
            </div>
          ) : null}
          <ActivityFeed
            key={`activity-${board.id}`}
            board={board}
            posts={posts}
            jobs={jobs}
            now={now}
            selectedId={selectedPost}
            onSelect={setSelectedPost}
            onNavigate={onNavigate}
          />
          <DiffSection boardId={board.id} checkpoints={checkpoints} diff={diff} diffLoading={diffLoading} diffError={diffError} onDiff={onDiff} />
        </div>
      </div>
    </>
  );
}

export function BoardsView(props: BoardsViewProps) {
  return (
    <main className="flex w-full flex-col gap-4 px-4 py-4 sm:px-6">
      <BoardPage key={props.detail?.board.id ?? "none"} {...props} />
    </main>
  );
}
