import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import type { ServerEventConnectionState } from "../hooks/useServerEvents";
import type { DashboardView } from "../router";
import { Button } from "./ui/button";

export type ViewNavProps = {
  current: DashboardView;
  connectionState?: ServerEventConnectionState;
  onNavigate: (path: string) => void;
  trailing?: ReactNode;
  onLogout?: () => void;
  loggingOut?: boolean;
};

const LINKS = [
  { view: "overview", label: "Overview", href: "/dashboard/" },
  { view: "console", label: "Jobs", href: "/dashboard/jobs" },
] as const;

export function ViewNav({ current, connectionState = "reconnecting", onNavigate, trailing, onLogout, loggingOut = false }: ViewNavProps) {
  const isLive = connectionState === "live";

  return (
    <header className="view-nav-bar sticky top-0 z-20 border-b border-border/80">
      <div className="mx-auto flex max-w-[1600px] flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 py-3 sm:px-6">
        <div className="flex items-center gap-6">
          <span className="text-sm font-semibold tracking-tight text-foreground">Refract</span>
          <nav aria-label="Views" className="flex items-center gap-1.5">
            {LINKS.map((link) => {
              // A board page belongs to the Overview, which lists the boards.
              const isCurrent = (current === "boards" ? "overview" : current) === link.view;
              return (
                <a
                  key={link.view}
                  href={link.href}
                  aria-current={isCurrent ? "page" : undefined}
                  onClick={(e) => {
                    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
                    e.preventDefault();
                    onNavigate(link.href);
                  }}
                  className={cn(
                    "view-nav-link inline-flex items-center justify-center rounded-md px-3 py-1.5 max-sm:min-h-10 text-sm font-medium transition duration-(--duration-fast) ease-(--ease-out) select-none active:scale-[0.97] motion-reduce:active:scale-100",
                    isCurrent ? "bg-secondary text-secondary-foreground" : "text-muted-foreground hover:bg-muted hover:text-foreground",
                  )}
                >
                  {link.label}
                </a>
              );
            })}
          </nav>
        </div>
        <div className="flex flex-wrap items-center gap-4 max-sm:contents">
          {trailing && <div className="min-w-0 max-sm:order-3 max-sm:w-full max-sm:overflow-x-auto">{trailing}</div>}
          <div role="status" aria-live="polite" aria-label="Live updates" className="inline-flex shrink-0 items-center gap-2 text-xs font-medium max-sm:order-2">
            <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", isLive ? "bg-success" : "bg-warning")} />
            <span className={isLive ? "text-foreground" : "text-warning-foreground"}>{isLive ? "Live" : "Reconnecting"}</span>
          </div>
          {onLogout && (
            <Button variant="ghost" size="sm" className="max-sm:order-2" disabled={loggingOut} onClick={onLogout}>
              Log out
            </Button>
          )}
        </div>
      </div>
    </header>
  );
}
