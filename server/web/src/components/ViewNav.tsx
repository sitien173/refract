import type { ReactNode } from "react";
import type { BoardSummary } from "../api";
import type { ServerEventConnectionState } from "../hooks/useServerEvents";
import type { DashboardView } from "../router";
import { Sidebar } from "./Sidebar";

export type ViewNavProps = {
  current: DashboardView;
  connectionState?: ServerEventConnectionState;
  onNavigate: (path: string) => void;
  trailing?: ReactNode;
  onLogout?: () => void;
  loggingOut?: boolean;
  /** How many items wait for the user; the count shows beside the Overview link, which lists them. */
  attentionCount?: number;
  boards?: BoardSummary[] | null;
  onOpenPalette?: () => void;
};

/** The one app header: a sticky top bar below `lg` and a fixed left sidebar from `lg`. */
export function ViewNav({ current, connectionState = "reconnecting", trailing, attentionCount = 0, boards = null, onLogout, ...actions }: ViewNavProps) {
  return (
    <header className="view-nav-bar sticky top-0 z-20 border-b border-border/80 lg:fixed lg:inset-y-0 lg:left-0 lg:w-56 lg:border-r lg:border-b-0">
      <Sidebar
        {...actions}
        view={current}
        attentionCount={attentionCount}
        boards={boards}
        quotas={trailing}
        live={connectionState === "live"}
        remote={onLogout !== undefined}
        onLogout={onLogout}
      />
    </header>
  );
}
