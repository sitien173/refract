import { ChevronRight } from "lucide-react";
import type * as React from "react";
import { useId, useState } from "react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { cn } from "@/lib/utils";

export const DASHBOARD_ROW_STORAGE_PREFIX = "refract.dashboard.row.";

export function dashboardRowStorageKey(id: string): string {
  return `${DASHBOARD_ROW_STORAGE_PREFIX}${id}`;
}

function readRowOpen(storageKey: string, defaultOpen: boolean): boolean {
  try {
    const stored = window.localStorage.getItem(storageKey);
    if (stored === "open") return true;
    if (stored === "closed") return false;
    return defaultOpen;
  } catch {
    return defaultOpen;
  }
}

function writeRowOpen(storageKey: string, open: boolean): void {
  try {
    window.localStorage.setItem(storageKey, open ? "open" : "closed");
  } catch {
    /* Storage may be unavailable; in-memory state keeps the row toggle working for this session. */
  }
}

export type DashboardRowProps = {
  id: string;
  title: string;
  summary?: React.ReactNode;
  defaultOpen?: boolean;
  className?: string;
  children: React.ReactNode;
};

export function DashboardRow({ id, title, summary, defaultOpen = true, className, children }: DashboardRowProps) {
  const storageKey = dashboardRowStorageKey(id);
  const headingId = useId();
  const [open, setOpen] = useState<boolean>(() => readRowOpen(storageKey, defaultOpen));

  const handleOpenChange = (nextOpen: boolean) => {
    setOpen(nextOpen);
    writeRowOpen(storageKey, nextOpen);
  };

  return (
    <section aria-labelledby={headingId} className={cn("flex min-w-0 flex-col", className)}>
      <Collapsible open={open} onOpenChange={handleOpenChange}>
        <h2 id={headingId} className="m-0">
          <CollapsibleTrigger className="flex w-full items-center gap-2 rounded-md border border-border bg-card px-3 py-1.5 text-left text-xs font-semibold tracking-wide text-foreground uppercase shadow-card hover:bg-accent">
            <ChevronRight aria-hidden="true" className="transcript-chevron size-3.5 shrink-0 text-muted-foreground" />
            <span>{title}</span>
            {summary && <span className="ml-auto font-normal tracking-normal text-muted-foreground normal-case">{summary}</span>}
          </CollapsibleTrigger>
        </h2>
        <CollapsibleContent className="min-w-0 pt-2">{children}</CollapsibleContent>
      </Collapsible>
    </section>
  );
}
