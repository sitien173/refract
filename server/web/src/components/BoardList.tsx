import { ChevronRight } from "lucide-react";
import type { BoardSummary } from "../api";
import { openBoards } from "../lib/board";
import { boardStatusLabel, isBoardBlocked, isBoardDone } from "../lib/overview";
import { boardPath } from "../router";
import { InAppLink } from "./InAppLink";
import { Badge, type BadgeTone } from "./ui/badge";

const SECTION = "flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card";
const HEADING = "text-lg font-semibold tracking-tight";

function statusBadge(status: string): { tone: BadgeTone; className?: string } {
  if (isBoardBlocked(status)) return { tone: "warning", className: "ring-1 ring-warning/40" };
  if (isBoardDone(status)) return { tone: "success" };
  return { tone: status.toUpperCase() === "ACTIVE" ? "running" : "neutral" };
}

function Alert({ message }: { message: string | null | undefined }) {
  return message ? (
    <p role="alert" className="text-sm text-destructive">
      {message}
    </p>
  ) : null;
}

export function BoardRows({ boards, onNavigate }: { boards: BoardSummary[]; onNavigate: (path: string) => void }) {
  return (
    <ul className="flex flex-col divide-y divide-border">
      {boards.map((board) => (
        <li key={board.id} className="flex flex-col gap-1 py-2 sm:h-9 sm:flex-row sm:items-center sm:justify-between sm:gap-4 sm:py-0">
          <div className="flex min-w-0 flex-col gap-1 sm:flex-row sm:items-center sm:gap-3">
            <div className="flex min-w-0 flex-wrap items-center gap-2 sm:flex-nowrap">
              <InAppLink href={boardPath(board.id)} onNavigate={onNavigate} className="text-base font-semibold break-all underline-offset-4 hover:underline sm:truncate">
                {board.slug}
              </InAppLink>
              <Badge {...statusBadge(board.status)}>{boardStatusLabel(board.status)}</Badge>
            </div>
            <p className="min-w-0 text-sm break-words text-foreground sm:truncate">
              {board.current_phase != null ? `Phase ${board.current_phase}${board.current_phase_title ? `: ${board.current_phase_title}` : ""}` : "No current phase"}
              {board.phases_total != null && (
                <span className="text-muted-foreground">
                  {" · "}
                  {board.phases_done != null ? `${board.phases_done} of ${board.phases_total} phases done` : `${board.phases_total} phases`}
                </span>
              )}
            </p>
          </div>
          <InAppLink
            href={boardPath(board.id)}
            onNavigate={onNavigate}
            className="inline-flex shrink-0 items-center gap-0.5 text-sm font-medium text-primary underline-offset-4 hover:underline"
          >
            Open board <span className="sr-only">{board.slug}</span>
            <ChevronRight aria-hidden="true" className="size-4" />
          </InAppLink>
        </li>
      ))}
    </ul>
  );
}

/**
 * The boards that are not done, grouped by project, one compact row per board: slug, status, current phase, phase progress when the server reports it,
 * and an Open board link. `headingLevel` is the level of the Boards heading; project headings are one level lower. */
export function BoardList({
  boards,
  loading,
  error,
  headingLevel,
  onNavigate,
}: {
  boards: BoardSummary[] | null;
  loading?: boolean;
  error?: string | null;
  headingLevel: 1 | 2;
  onNavigate: (path: string) => void;
}) {
  const groups = new Map<string, BoardSummary[]>();
  for (const board of openBoards(boards ?? []).sort((a, b) => a.project.localeCompare(b.project) || a.slug.localeCompare(b.slug))) {
    groups.set(board.project, [...(groups.get(board.project) ?? []), board]);
  }
  const Title = `h${headingLevel}` as const;
  const ProjectTitle = `h${headingLevel + 1}` as "h2" | "h3";
  return (
    <section aria-labelledby="boards-heading" className="flex flex-col gap-4">
      <div className="flex flex-wrap items-baseline justify-between gap-x-4">
        <Title id="boards-heading" className={headingLevel === 1 ? "text-2xl font-semibold tracking-tight" : HEADING}>
          {headingLevel === 1 ? "Boards" : "Open boards"}
        </Title>
        {headingLevel === 2 && (
          <InAppLink href="/dashboard/boards" onNavigate={onNavigate} className="text-sm font-medium text-primary underline-offset-4 hover:underline">
            All boards
          </InAppLink>
        )}
      </div>
      <Alert message={error} />
      {loading && !boards ? <p className="text-sm text-muted-foreground">Loading boards</p> : null}
      {boards && boards.length === 0 ? <p className="text-sm text-muted-foreground">No boards yet. A plan run creates one.</p> : null}
      {boards && boards.length > 0 && groups.size === 0 ? <p className="text-sm text-muted-foreground">No open boards.</p> : null}
      {[...groups].map(([project, items], index) => (
        <section key={project} aria-labelledby={`board-project-${index}`} className={SECTION}>
          <ProjectTitle id={`board-project-${index}`} className="break-all font-mono text-sm">
            {project || "Unknown project"}
          </ProjectTitle>
          <BoardRows boards={items} onNavigate={onNavigate} />
        </section>
      ))}
    </section>
  );
}
