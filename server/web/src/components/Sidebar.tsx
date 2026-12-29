import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import type { BoardSummary } from "../api";
import { openBoards } from "../lib/board";
import { boardStatusLabel, isBoardBlocked } from "../lib/overview";
import { boardPath, type DashboardView } from "../router";
import { InAppLink } from "./InAppLink";
import { ThemeControl } from "./ThemeControl";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";

export type SidebarProps = {
  view: DashboardView;
  attentionCount: number;
  boards: BoardSummary[] | null;
  quotas: ReactNode;
  live: boolean;
  remote: boolean;
  onNavigate: (path: string) => void;
  onLogout?: () => void;
  loggingOut?: boolean;
  onOpenPalette?: () => void;
};

const LINKS = [
  { view: "overview", label: "Overview", href: "/dashboard/" },
  { view: "console", label: "Jobs", href: "/dashboard/jobs" },
  { view: "boards-index", label: "Boards", href: "/dashboard/boards" },
  { view: "memory", label: "Memory", href: "/dashboard/memory" },
] as const;

const OPEN_BOARD_LIMIT = 5;
const SHORTCUT = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘K" : "Ctrl+K";

function dotClass(status: string): string {
  if (isBoardBlocked(status)) return "bg-warning";
  return status.toUpperCase() === "ACTIVE" ? "bg-primary" : "bg-muted-foreground";
}

/**
 * The content of the app header: a wrapping top bar below `lg` and a sidebar column from `lg`.
 * One tree serves both forms, so each control exists once; the `order` classes set the visual order.
 */
export function Sidebar({ view, attentionCount, boards, quotas, live, remote, onNavigate, onLogout, loggingOut = false, onOpenPalette }: SidebarProps) {
  const open = openBoards(boards ?? []);

  return (
    <div className="mx-auto flex max-w-[1600px] flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3 sm:px-6 lg:h-full lg:flex-col lg:flex-nowrap lg:items-stretch lg:gap-3 lg:overflow-y-auto lg:px-3">
      <span className="text-sm font-semibold tracking-tight text-foreground lg:order-1 lg:px-3">Refract</span>
      {onOpenPalette && (
        <Button variant="outline" size="sm" className="lg:order-3 lg:justify-between lg:gap-1 lg:px-2" onClick={onOpenPalette}>
          <span className="min-w-0 truncate">Open command palette</span>
          <span aria-hidden="true" className="hidden shrink-0 text-xs font-normal text-muted-foreground lg:inline">
            {SHORTCUT}
          </span>
        </Button>
      )}
      <nav aria-label="Views" className="flex flex-wrap items-center gap-1.5 lg:order-4 lg:flex-col lg:flex-nowrap lg:items-stretch lg:gap-0.5">
        {LINKS.map((link) => {
          // A board page belongs to the Boards index.
          const isCurrent = (view === "boards" ? "boards-index" : view) === link.view;
          return (
            <div key={link.view} className="flex items-center gap-1.5">
              <a
                href={link.href}
                aria-current={isCurrent ? "page" : undefined}
                onClick={(e) => {
                  if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
                  e.preventDefault();
                  onNavigate(link.href);
                }}
                className={cn(
                  "view-nav-link inline-flex items-center justify-center rounded-md px-3 py-1.5 max-sm:min-h-10 text-sm font-medium transition duration-(--duration-fast) ease-(--ease-out) select-none active:scale-[0.97] motion-reduce:active:scale-100 lg:flex-1 lg:justify-start",
                  isCurrent ? "bg-selected text-foreground" : "text-muted-foreground hover:bg-muted hover:text-foreground",
                )}
              >
                {link.label}
              </a>
              {link.view === "overview" && attentionCount > 0 && (
                <Badge tone="warning" className="tabular-nums">
                  {attentionCount}
                  <span className="sr-only"> waiting</span>
                </Badge>
              )}
              {link.view === "boards-index" && open.length > 0 && (
                <Badge tone="neutral" className="tabular-nums max-lg:hidden">
                  {open.length}
                  <span className="sr-only"> open</span>
                </Badge>
              )}
            </div>
          );
        })}
      </nav>
      {open.length > 0 && (
        <nav aria-label="Open boards" className="hidden lg:order-5 lg:block">
          <p aria-hidden="true" className="px-3 pb-1 text-xs font-medium text-muted-foreground">
            Open boards
          </p>
          <ul className="flex flex-col">
            {open.slice(0, OPEN_BOARD_LIMIT).map((board) => {
              const phase = board.current_phase != null && board.current_phase > 0 ? board.current_phase : null;
              return (
                <li key={board.id}>
                  <InAppLink
                    href={boardPath(board.id)}
                    onNavigate={onNavigate}
                    className="flex items-center gap-2 rounded-md px-3 py-1.5 text-xs text-muted-foreground hover:bg-muted hover:text-foreground"
                  >
                    <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", dotClass(board.status))} />
                    <span className="min-w-0 flex-1 truncate">{board.slug}</span>
                    {phase !== null && (
                      <span aria-hidden="true" className="shrink-0 tabular-nums">
                        P{phase}
                      </span>
                    )}
                    <span className="sr-only">
                      {phase !== null && `, phase ${phase}`}, {boardStatusLabel(board.status)}
                    </span>
                  </InAppLink>
                </li>
              );
            })}
          </ul>
        </nav>
      )}
      {quotas && <div className="ml-auto min-w-0 max-sm:order-3 max-sm:w-full max-sm:overflow-x-auto lg:order-6 lg:mt-auto lg:ml-0">{quotas}</div>}
      <div
        role="status"
        aria-live="polite"
        aria-label="Live updates"
        className={cn("inline-flex shrink-0 items-center gap-2 text-xs font-medium max-sm:order-2 lg:order-2 lg:ml-0 lg:px-3", !quotas && "ml-auto")}
      >
        <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", live ? "bg-success" : "bg-warning")} />
        <span className={live ? "text-foreground" : "text-warning-foreground"}>{live ? "Live" : "Reconnecting"}</span>
      </div>
      <div className={cn("max-sm:order-2 lg:order-7", !quotas && "lg:mt-auto")}>
        <ThemeControl />
      </div>
      {remote && onLogout && (
        <Button variant="ghost" size="sm" className="max-sm:order-2 lg:order-8 lg:justify-start" disabled={loggingOut} onClick={onLogout}>
          Log out
        </Button>
      )}
    </div>
  );
}
