import { Activity, BarChart3, Briefcase, type LucideIcon, Server } from "lucide-react";
import { cn } from "@/lib/utils";
import { type MiniAppScreen, miniAppJobsPath, miniAppOverviewPath, miniAppTargetsPath, miniAppUsagePath } from "./router";

export type MiniAppNavProps = {
  current: MiniAppScreen;
  onNavigate: (path: string) => void;
};

type NavItem = {
  screen: MiniAppScreen;
  label: string;
  href: string;
  icon: LucideIcon;
};

const NAV_ITEMS: readonly NavItem[] = [
  { screen: "overview", label: "Overview", href: miniAppOverviewPath(), icon: Activity },
  { screen: "jobs", label: "Jobs", href: miniAppJobsPath(), icon: Briefcase },
  { screen: "usage", label: "Usage", href: miniAppUsagePath(), icon: BarChart3 },
  { screen: "targets", label: "Targets", href: miniAppTargetsPath(), icon: Server },
];

export function MiniAppNav({ current, onNavigate }: MiniAppNavProps) {
  return (
    <nav aria-label="Mini app navigation" className="miniapp-tabbar fixed inset-x-0 bottom-0 z-20 border-t border-border">
      <div className="mx-auto grid max-w-xl grid-cols-4">
        {NAV_ITEMS.map(({ screen, label, href, icon: Icon }) => {
          const active = screen === current;
          return (
            <a
              key={screen}
              href={href}
              aria-current={active ? "page" : undefined}
              onClick={(event) => {
                if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
                event.preventDefault();
                onNavigate(href);
              }}
              className={cn(
                "flex min-h-14 flex-col items-center justify-center gap-1 px-1 py-2 text-[11px] font-medium transition-colors select-none",
                active ? "text-primary" : "text-muted-foreground hover:text-foreground",
              )}
            >
              <Icon aria-hidden="true" className="size-5 shrink-0" />
              <span>{label}</span>
            </a>
          );
        })}
      </div>
    </nav>
  );
}
