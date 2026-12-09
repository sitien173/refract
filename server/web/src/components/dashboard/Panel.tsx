import type * as React from "react";
import { useId } from "react";
import { cn } from "@/lib/utils";

export type PanelProps = {
  title: string;
  description?: string;
  rangeLabel?: string | null;
  action?: React.ReactNode;
  error?: string | null;
  hasData?: boolean;
  loading?: boolean;
  loadingText?: string;
  className?: string;
  children?: React.ReactNode;
};

export function Panel({ title, description, rangeLabel, action, error, hasData = true, loading = false, loadingText = "Loading…", className, children }: PanelProps) {
  const titleId = useId();

  return (
    <section aria-labelledby={titleId} className={cn("flex min-w-0 flex-col gap-2 rounded-md border border-border bg-card p-3 shadow-card", className)}>
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <h3 id={titleId} className="truncate text-xs font-semibold tracking-tight text-foreground">
            {title}
          </h3>
          {description && <p className="mt-0.5 text-[11px] leading-snug text-muted-foreground">{description}</p>}
        </div>
        {(rangeLabel || action) && (
          <div className="flex shrink-0 items-center gap-1.5">
            {rangeLabel && <span className="rounded bg-muted px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground tabular-nums">{rangeLabel}</span>}
            {action}
          </div>
        )}
      </div>
      {error && (
        <div className="callout callout-error px-2.5 py-1.5 text-xs" role="alert">
          {hasData ? `Refresh failed: ${error}` : error}
        </div>
      )}
      {loading && !hasData && (
        <p role="status" className="text-xs text-muted-foreground">
          {loadingText}
        </p>
      )}
      {hasData && children}
    </section>
  );
}
