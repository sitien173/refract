import { ChevronRight } from "lucide-react";
import type { ReactNode } from "react";
import type { BoardSummary } from "../api";
import { boardStatusLabel, isBoardBlocked, isBoardDone } from "../lib/overview";
import { boardPath } from "../router";

const SECTION = "flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card";
const HEADING = "text-lg font-semibold tracking-tight";

function InAppLink({ href, onNavigate, className, children }: { href: string; onNavigate: (path: string) => void; className?: string; children: ReactNode }) {
  return (
    <a
      href={href}
      className={className ?? "font-medium underline-offset-4 hover:underline"}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
        e.preventDefault();
        onNavigate(href);
      }}
    >
      {children}
    </a>
  );
}

function statusBadgeClass(status: string): string {
  if (isBoardBlocked(status)) return "bg-warning-surface text-warning-foreground ring-1 ring-warning/40";
  if (isBoardDone(status)) return "bg-success/12 text-success";
  if (status.toUpperCase() === "ACTIVE") return "bg-primary/12 text-primary";
  return "bg-muted text-foreground";
}

function Alert({ message }: { message: string | null | undefined }) {
  return message ? (
    <p role="alert" className="text-sm text-destructive">
      {message}
    </p>
  ) : null;
}

/**
 * The boards grouped by project, one compact row per board: slug, status, current phase, phase progress when the server reports it,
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
  for (const board of [...(boards ?? [])].sort((a, b) => a.project.localeCompare(b.project) || a.slug.localeCompare(b.slug))) {
    groups.set(board.project, [...(groups.get(board.project) ?? []), board]);
  }
  const Title = `h${headingLevel}` as const;
  const ProjectTitle = `h${headingLevel + 1}` as "h2" | "h3";
  return (
    <section aria-labelledby="boards-heading" className="flex flex-col gap-4">
      <Title id="boards-heading" className={headingLevel === 1 ? "text-2xl font-semibold tracking-tight" : HEADING}>
        Boards
      </Title>
      <Alert message={error} />
      {loading && !boards ? <p className="text-sm text-muted-foreground">Loading boards</p> : null}
      {boards && boards.length === 0 ? <p className="text-sm text-muted-foreground">No boards yet. A plan run creates one.</p> : null}
      {[...groups].map(([project, items], index) => (
        <section key={project} aria-labelledby={`board-project-${index}`} className={SECTION}>
          <ProjectTitle id={`board-project-${index}`} className="break-all font-mono text-sm">
            {project || "Unknown project"}
          </ProjectTitle>
          <ul className="flex flex-col divide-y divide-border">
            {items.map((board) => (
              <li key={board.id} className="flex flex-col gap-2 py-3 sm:flex-row sm:items-center sm:justify-between sm:gap-4">
                <div className="flex min-w-0 flex-col gap-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <InAppLink href={boardPath(board.id)} onNavigate={onNavigate} className="text-base font-semibold break-all underline-offset-4 hover:underline">
                      {board.slug}
                    </InAppLink>
                    <span className={`rounded-full px-2 py-0.5 text-xs font-semibold ${statusBadgeClass(board.status)}`}>{boardStatusLabel(board.status)}</span>
                  </div>
                  <p className="text-sm break-words text-foreground">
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
        </section>
      ))}
    </section>
  );
}
