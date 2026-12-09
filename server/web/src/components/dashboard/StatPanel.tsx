import type * as React from "react";
import { useId } from "react";
import { cn } from "@/lib/utils";

export type StatPanelTone = "neutral" | "success" | "warning" | "error";

export type StatPanelProps = {
  title: string;
  value: string;
  unit?: string;
  detail?: string;
  badge?: string;
  rangeLabel?: string | null;
  tone?: StatPanelTone;
  muted?: boolean;
  href?: string;
  onNavigate?: (path: string) => void;
  error?: string | null;
  hasData?: boolean;
  loading?: boolean;
  className?: string;
};

function toneContainerClass(tone: StatPanelTone): string {
  switch (tone) {
    case "error":
      return "border-destructive/30 bg-error-surface text-error-foreground";
    case "warning":
      return "border-warning/30 bg-warning-surface text-warning-foreground";
    case "success":
      return "border-success/30 bg-card text-card-foreground";
    default:
      return "border-border bg-card text-card-foreground";
  }
}

function toneBadgeClass(tone: StatPanelTone): string {
  switch (tone) {
    case "error":
      return "bg-destructive/12 text-error-foreground";
    case "warning":
      return "bg-warning/15 text-warning-foreground";
    case "success":
      return "bg-success/12 text-success";
    default:
      return "bg-muted text-muted-foreground";
  }
}

function toneDotClass(tone: StatPanelTone): string {
  switch (tone) {
    case "error":
      return "bg-destructive";
    case "warning":
      return "bg-warning";
    case "success":
      return "bg-success";
    default:
      return "bg-muted-foreground";
  }
}

function handleLinkClick(event: React.MouseEvent<HTMLAnchorElement>, href: string, onNavigate?: (path: string) => void) {
  if (!onNavigate || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) {
    return;
  }
  event.preventDefault();
  onNavigate(href);
}

export function StatPanel({
  title,
  value,
  unit,
  detail,
  badge,
  rangeLabel,
  tone = "neutral",
  muted = false,
  href,
  onNavigate,
  error,
  hasData = true,
  loading = false,
  className,
}: StatPanelProps) {
  const titleId = useId();
  const content = (
    <>
      <div className="flex items-center justify-between gap-2">
        <span id={titleId} className="truncate text-xs font-medium">
          {title}
        </span>
        {(rangeLabel || badge) && (
          <div className="flex shrink-0 items-center gap-1.5">
            {rangeLabel && <span className="rounded bg-muted px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground tabular-nums">{rangeLabel}</span>}
            {badge && (
              <span className={cn("inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium", toneBadgeClass(tone))}>
                {tone !== "neutral" && <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", toneDotClass(tone))} />}
                <span>{badge}</span>
              </span>
            )}
          </div>
        )}
      </div>
      {error && (
        <div className="callout callout-error px-2 py-1 text-[11px]" role="alert">
          {hasData ? `Refresh failed: ${error}` : error}
        </div>
      )}
      {loading && !hasData ? (
        <p role="status" className="text-xs text-muted-foreground">
          Loading…
        </p>
      ) : (
        hasData && (
          <>
            <div className="flex items-baseline gap-1">
              <span className={cn("tracking-tight tabular-nums", muted ? "text-sm font-medium text-muted-foreground" : "text-2xl font-semibold")}>{value}</span>
              {unit && <span className="text-xs opacity-80">{unit}</span>}
            </div>
            {detail && <div className={cn("truncate text-xs tabular-nums", tone === "neutral" || tone === "success" ? "text-muted-foreground" : "opacity-90")}>{detail}</div>}
          </>
        )
      )}
    </>
  );

  const sharedClasses = cn("flex min-w-0 flex-col justify-between gap-1.5 rounded-md border p-3 shadow-card", toneContainerClass(tone), className);

  if (href) {
    return (
      <a
        href={href}
        data-tone={tone}
        onClick={(event) => handleLinkClick(event, href, onNavigate)}
        className={cn(sharedClasses, "select-none hover:brightness-[0.985] active:scale-[0.98] motion-reduce:active:scale-100")}
      >
        {content}
      </a>
    );
  }

  return (
    <section aria-labelledby={titleId} data-tone={tone} className={sharedClasses}>
      {content}
    </section>
  );
}
