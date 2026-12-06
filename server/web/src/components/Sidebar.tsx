import { Activity, CircleHelp, Columns3, List, Search } from "lucide-react";
import { cn } from "@/lib/utils";
import { getBinding } from "../keyboard";
import { BOARD_PATH, type DashboardView, JOBS_PATH, LIVE_PATH } from "../router";

export type SidebarProps = {
  current: DashboardView;
  onNavigate: (path: string) => void;
  onOpenPalette?: () => void;
  onOpenHelp?: () => void;
};

const NAV_ITEMS = [
  { view: "live", label: "Live", href: LIVE_PATH, hint: getBinding("nav.live")?.keyLabel ?? "g l", Icon: Activity },
  { view: "jobs", label: "Jobs", href: JOBS_PATH, hint: getBinding("nav.jobs")?.keyLabel ?? "g j", Icon: List },
  { view: "board", label: "Board", href: BOARD_PATH, hint: getBinding("nav.board")?.keyLabel ?? "g b", Icon: Columns3 },
] as const;

const PALETTE_HINT = "Ctrl+K";
const HELP_HINT = getBinding("help.open")?.keyLabel ?? "?";

export function Sidebar({ current, onNavigate, onOpenPalette, onOpenHelp }: SidebarProps) {
  return (
    <aside aria-label="Sidebar" className="flex h-full w-14 shrink-0 flex-col border-r border-divider bg-card lg:w-52">
      <div className="flex h-11 shrink-0 items-center justify-center gap-2 border-b border-divider px-3 lg:justify-start">
        <span aria-hidden="true" className="flex size-7 shrink-0 items-center justify-center rounded-md bg-primary text-[0.8125rem] font-semibold text-primary-foreground">
          R
        </span>
        <span className="sr-only text-sm font-semibold tracking-tight text-foreground lg:not-sr-only">Refract</span>
      </div>
      <nav aria-label="Views" className="flex flex-1 flex-col gap-1 p-2">
        {NAV_ITEMS.map(({ view, label, href, hint, Icon }) => {
          const isCurrent = current === view;
          return (
            <a
              key={view}
              href={href}
              aria-label={label}
              title={`${label} (${hint})`}
              aria-current={isCurrent ? "page" : undefined}
              onClick={(event) => {
                if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
                event.preventDefault();
                onNavigate(href);
              }}
              className={cn(
                "flex h-9 items-center justify-center gap-2.5 rounded-md px-2 text-sm font-medium select-none lg:justify-start lg:px-2.5",
                isCurrent ? "bg-secondary text-secondary-foreground" : "text-muted-foreground hover:bg-accent hover:text-accent-foreground",
              )}
            >
              <Icon aria-hidden="true" className="size-4 shrink-0" />
              <span className="sr-only lg:not-sr-only">{label}</span>
              <kbd className="ml-auto hidden rounded-sm border border-divider bg-background px-1.5 py-0.5 font-mono text-[0.8125rem] leading-none text-muted-foreground lg:inline-block">
                {hint}
              </kbd>
            </a>
          );
        })}
      </nav>
      <div className="mt-auto flex flex-col gap-1 border-t border-divider p-2">
        <button
          type="button"
          aria-label="Command palette"
          title={`Command palette (${getBinding("palette.open")?.keyLabel ?? PALETTE_HINT})`}
          onClick={() => onOpenPalette?.()}
          className="flex h-9 items-center justify-center gap-2.5 rounded-md px-2 text-sm font-medium text-muted-foreground select-none hover:bg-accent hover:text-accent-foreground lg:justify-start lg:px-2.5"
        >
          <Search aria-hidden="true" className="size-4 shrink-0" />
          <span className="sr-only lg:not-sr-only">Command</span>
          <kbd className="ml-auto hidden rounded-sm border border-divider bg-background px-1.5 py-0.5 font-mono text-[0.8125rem] leading-none text-muted-foreground lg:inline-block">
            {PALETTE_HINT}
          </kbd>
        </button>
        <button
          type="button"
          aria-label="Keyboard shortcuts"
          title={`Keyboard shortcuts (${HELP_HINT})`}
          onClick={() => onOpenHelp?.()}
          className="flex h-9 items-center justify-center gap-2.5 rounded-md px-2 text-sm font-medium text-muted-foreground select-none hover:bg-accent hover:text-accent-foreground lg:justify-start lg:px-2.5"
        >
          <CircleHelp aria-hidden="true" className="size-4 shrink-0" />
          <span className="sr-only lg:not-sr-only">Shortcuts</span>
          <kbd className="ml-auto hidden rounded-sm border border-divider bg-background px-1.5 py-0.5 font-mono text-[0.8125rem] leading-none text-muted-foreground lg:inline-block">
            {HELP_HINT}
          </kbd>
        </button>
      </div>
    </aside>
  );
}
