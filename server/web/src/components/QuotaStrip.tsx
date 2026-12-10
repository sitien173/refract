import { Progress } from "@/components/ui/progress";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import type { ProviderQuota, QuotaStatus, Quotas, QuotaWindow } from "../api";
import { useMediaQuery } from "../hooks/useMediaQuery";

export const QUOTA_STATUS_LABELS: Record<QuotaStatus, string> = {
  ok: "OK",
  disabled: "Disabled",
  no_login: "No login",
  login_expired: "Login expired",
  unavailable: "Unavailable",
  error: "Error",
};

export const NO_WINDOWS_MESSAGE = "No quota windows reported";

export function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.min(100, Math.max(0, value));
}

export function formatPercent(value: number): string {
  return `${Math.round(clampPercent(value))}%`;
}

export function formatPercentUsed(usedPercent: number): string {
  return `${formatPercent(usedPercent)} used`;
}

export function peakWindow(windows: readonly QuotaWindow[]): QuotaWindow | null {
  let peak: QuotaWindow | null = null;
  for (const win of windows) {
    if (!peak || clampPercent(win.used_percent) > clampPercent(peak.used_percent)) {
      peak = win;
    }
  }
  return peak;
}

const FIVE_HOUR_MINUTES = 300;

/** The header strip shows the 5h window (the most used one when a provider has several); without one, the peak window. */
export function headerWindow(windows: readonly QuotaWindow[]): QuotaWindow | null {
  return peakWindow(windows.filter((win) => win.window_minutes === FIVE_HOUR_MINUTES)) ?? peakWindow(windows);
}

export function quotaIndicatorClass(usedPercent: number, stale: boolean): string {
  if (stale) return "bg-muted-foreground";
  const clamped = clampPercent(usedPercent);
  if (clamped >= 90) return "bg-destructive";
  if (clamped >= 75) return "bg-warning-foreground";
  return "bg-primary";
}

function formatUtcTimestamp(timestampMs: number): string {
  const date = new Date(timestampMs);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getUTCFullYear()}-${pad(date.getUTCMonth() + 1)}-${pad(date.getUTCDate())} ${pad(date.getUTCHours())}:${pad(date.getUTCMinutes())} UTC`;
}

export function formatResetTime(resetsAt: string | null, now = Date.now()): string | null {
  if (!resetsAt) return null;
  const timestamp = Date.parse(resetsAt);
  if (!Number.isFinite(timestamp)) return resetsAt;
  const diffMs = timestamp - now;
  if (diffMs <= 0) return formatUtcTimestamp(timestamp);
  if (diffMs < 60_000) return "in <1m";
  if (diffMs < 3_600_000) return `in ${Math.ceil(diffMs / 60_000)}m`;
  if (diffMs < 86_400_000) {
    const hours = Math.floor(diffMs / 3_600_000);
    const minutes = Math.floor((diffMs % 3_600_000) / 60_000);
    return minutes > 0 ? `in ${hours}h ${minutes}m` : `in ${hours}h`;
  }
  const days = Math.floor(diffMs / 86_400_000);
  const hours = Math.floor((diffMs % 86_400_000) / 3_600_000);
  return hours > 0 ? `in ${days}d ${hours}h` : `in ${days}d`;
}

export function providerHint(provider: ProviderQuota): string | null {
  if (provider.status === "ok" && provider.windows.length === 0) return NO_WINDOWS_MESSAGE;
  return provider.hint;
}

function statusTextClass(status: QuotaStatus): string {
  if (status === "error" || status === "login_expired") return "text-error-foreground";
  if (status === "no_login" || status === "unavailable") return "text-warning-foreground";
  return "text-muted-foreground";
}

const QUOTAS_PATH = "/dashboard/#quotas";

export type QuotaStripProps = {
  quotas: Quotas | null;
  loading?: boolean;
  error?: string | null;
  now?: number;
  onNavigate?: (path: string) => void;
};

export function QuotaStrip({ quotas, loading, error, now, onNavigate }: QuotaStripProps) {
  const isWide = useMediaQuery("(min-width: 40rem)");
  if (error && !quotas) {
    return (
      <section aria-label="Quota summary" className="flex items-center">
        <p role="status" className="text-xs text-error-foreground">
          Quotas unavailable
        </p>
      </section>
    );
  }

  if (loading && !quotas) {
    return (
      <section aria-label="Quota summary" className="flex items-center">
        <p role="status" className="text-xs text-muted-foreground">
          Loading quotas…
        </p>
      </section>
    );
  }

  if (!quotas || quotas.providers.length === 0) {
    return null;
  }

  if (!isWide) {
    return (
      <section aria-label="Quota summary" className="flex items-center gap-2">
        {quotas.providers.map((provider) => {
          const peak = headerWindow(provider.windows);
          return (
            <a
              key={provider.id}
              href={QUOTAS_PATH}
              onClick={(e) => {
                if (!onNavigate || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
                e.preventDefault();
                onNavigate(QUOTAS_PATH);
              }}
              data-stale={provider.stale ? "true" : undefined}
              className={cn(
                "inline-flex min-h-10 shrink-0 items-center gap-2 rounded-md px-2.5 py-1 text-xs text-foreground",
                provider.stale ? "border border-dashed border-warning-foreground/50 bg-warning-surface/60" : "border border-border bg-card",
              )}
            >
              <span className="font-medium">{provider.label}</span>
              {peak ? (
                <>
                  <span className="tabular-nums text-muted-foreground">{`${peak.window_minutes === FIVE_HOUR_MINUTES ? "5h " : ""}${formatPercentUsed(peak.used_percent)}`}</span>
                  {provider.stale && <span className="rounded-sm bg-warning-surface px-1 py-0.5 text-[0.6875rem] font-medium text-warning-foreground">Stale</span>}
                </>
              ) : (
                <span className={statusTextClass(provider.status)}>{provider.status === "ok" ? "No data" : QUOTA_STATUS_LABELS[provider.status]}</span>
              )}
            </a>
          );
        })}
      </section>
    );
  }

  return (
    <section aria-label="Quota summary" className="flex flex-wrap items-center gap-2">
      <TooltipProvider>
        {quotas.providers.map((provider) => {
          const peak = headerWindow(provider.windows);
          const hint = providerHint(provider);
          const triggerClass = provider.stale
            ? "inline-flex items-center gap-2 rounded-md border border-dashed border-warning-foreground/50 bg-warning-surface/60 px-2.5 py-1 text-xs text-foreground transition-colors hover:bg-warning-surface motion-reduce:transition-none"
            : "inline-flex items-center gap-2 rounded-md border border-border bg-card px-2.5 py-1 text-xs text-foreground transition-colors hover:bg-accent motion-reduce:transition-none";

          return (
            <Tooltip key={provider.id}>
              <TooltipTrigger type="button" data-stale={provider.stale ? "true" : undefined} className={triggerClass}>
                <span className="font-medium">{provider.label}</span>
                {peak ? (
                  <>
                    <Progress
                      value={clampPercent(peak.used_percent)}
                      aria-label={`${provider.label} quota`}
                      aria-valuetext={`${peak.window_minutes === FIVE_HOUR_MINUTES ? "5h " : ""}${formatPercentUsed(peak.used_percent)}${provider.stale ? " (stale)" : ""}`}
                      className="w-16"
                      indicatorClassName={quotaIndicatorClass(peak.used_percent, provider.stale)}
                    />
                    <span className="tabular-nums text-muted-foreground">{`${peak.window_minutes === FIVE_HOUR_MINUTES ? "5h " : ""}${formatPercentUsed(peak.used_percent)}`}</span>
                    {provider.stale && <span className="rounded-sm bg-warning-surface px-1 py-0.5 text-[0.6875rem] font-medium text-warning-foreground">Stale</span>}
                  </>
                ) : (
                  <span className={statusTextClass(provider.status)}>{provider.status === "ok" ? "No data" : QUOTA_STATUS_LABELS[provider.status]}</span>
                )}
              </TooltipTrigger>
              <TooltipContent>
                <div className="flex flex-col gap-1.5">
                  <div className="flex items-center justify-between gap-3">
                    <span className="font-semibold text-foreground">{provider.label}</span>
                    <span className="flex items-center gap-1.5">
                      {provider.stale && <span className="rounded-sm bg-warning-surface px-1 py-0.5 text-[0.6875rem] font-medium text-warning-foreground">Stale</span>}
                      <span className={statusTextClass(provider.status)}>{QUOTA_STATUS_LABELS[provider.status]}</span>
                    </span>
                  </div>
                  {provider.windows.length > 0 && (
                    <ul className="flex flex-col gap-1">
                      {provider.windows.map((win) => {
                        const resetText = formatResetTime(win.resets_at, now);
                        return (
                          <li key={win.id} className="flex items-baseline justify-between gap-3">
                            <span className="font-medium text-foreground">{win.label}</span>
                            <span className="flex items-baseline gap-2 tabular-nums">
                              <span>{formatPercentUsed(win.used_percent)}</span>
                              {win.resets_at && resetText && (
                                <time dateTime={win.resets_at} title={win.resets_at} className="text-muted-foreground">
                                  Resets {resetText}
                                </time>
                              )}
                            </span>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                  {hint && <p className={provider.status === "error" || provider.status === "login_expired" ? "text-error-foreground" : "text-muted-foreground"}>{hint}</p>}
                  {provider.fetched_at && (
                    <p className={provider.stale ? "text-warning-foreground" : "text-muted-foreground"}>
                      {provider.stale ? "Last updated " : "Updated "}
                      <time dateTime={provider.fetched_at}>{provider.fetched_at}</time>
                    </p>
                  )}
                </div>
              </TooltipContent>
            </Tooltip>
          );
        })}
      </TooltipProvider>
    </section>
  );
}
