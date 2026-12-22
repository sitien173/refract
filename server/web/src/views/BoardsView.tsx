import { type MouseEvent, useState } from "react";
import type { BoardDetail, BoardDiff } from "../api";
import { ActivityFeed } from "./board/ActivityFeed";
import { AgentsSection } from "./board/AgentsSection";
import { Alert, InAppLink, useNow } from "./board/common";
import { type DiffRange, DiffSection } from "./board/DiffSection";
import { PhaseJournalSection } from "./board/PhaseJournal";
import { PhaseTimeline } from "./board/PhaseTimeline";
import { SummaryStrip } from "./board/SummaryStrip";

export { BoardList } from "../components/BoardList";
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
  { id: "board-agents", label: "Agents" },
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
  const [journalPhase, setJournalPhase] = useState<number | null>(null);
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
  const showPost = (id: number) => {
    setSelectedPost(id);
    const panel = document.getElementById("board-post-detail");
    panel?.scrollIntoView({ block: "start" });
    panel?.focus({ preventScroll: true });
  };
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
      <SummaryStrip board={board} now={now} />
      <AgentsSection key={`agents-${board.id}`} board={board} jobs={jobs} posts={posts} now={now} onNavigate={onNavigate} onShowPost={showPost} />
      <PhaseTimeline key={`phases-${board.id}`} board={board} now={now} selected={journalPhase} onSelect={setJournalPhase} />
      {journalPhase !== null ? <PhaseJournalSection boardId={board.id} phase={journalPhase} /> : null}
      <ActivityFeed key={`activity-${board.id}`} board={board} posts={posts} jobs={jobs} now={now} selectedId={selectedPost} onSelect={setSelectedPost} onNavigate={onNavigate} />
      <DiffSection boardId={board.id} checkpoints={checkpoints} diff={diff} diffLoading={diffLoading} diffError={diffError} onDiff={onDiff} />
    </>
  );
}

export function BoardsView(props: BoardsViewProps) {
  return (
    <main className="mx-auto flex w-full max-w-[1600px] flex-col gap-4 px-4 py-4 sm:px-6">
      <BoardPage key={props.detail?.board.id ?? "none"} {...props} />
    </main>
  );
}
