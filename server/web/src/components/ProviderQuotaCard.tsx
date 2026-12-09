import { Progress } from "@/components/ui/progress";
import type { ProviderQuota, QuotaStatus } from "../api";
import { clampPercent, formatPercentUsed, formatResetTime, providerHint, QUOTA_STATUS_LABELS, quotaIndicatorClass } from "./QuotaStrip";

function statusBadgeClass(status: QuotaStatus): string {
  if (status === "error" || status === "login_expired") return "bg-error-surface text-error-foreground";
  if (status === "no_login" || status === "unavailable") return "bg-warning-surface text-warning-foreground";
  return "bg-muted text-muted-foreground";
}

function hintClass(provider: ProviderQuota): string {
  if (provider.stale) return "callout callout-warning text-xs";
  if (provider.status === "error" || provider.status === "login_expired") return "callout callout-error text-xs";
  if (provider.status === "no_login" || provider.status === "unavailable") return "callout callout-warning text-xs";
  return "text-sm text-muted-foreground";
}

export function ProviderQuotaCard({ provider, now }: { provider: ProviderQuota; now?: number }) {
  const hint = providerHint(provider);
  const cardClass = provider.stale
    ? "flex flex-col gap-3 rounded-lg border border-dashed border-warning-foreground/50 bg-warning-surface/40 p-4 shadow-card"
    : "flex flex-col gap-3 rounded-lg bg-card p-4 shadow-card";

  return (
    <article aria-label={`${provider.label} quota`} data-stale={provider.stale ? "true" : undefined} className={cardClass}>
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-base font-semibold tracking-tight">{provider.label}</h3>
        <div className="flex items-center gap-1.5">
          {provider.stale && <span className="rounded-sm bg-warning-surface px-2 py-0.5 text-xs font-medium text-warning-foreground">Stale</span>}
          <span className={`rounded-sm px-2 py-0.5 text-xs font-medium ${statusBadgeClass(provider.status)}`}>{QUOTA_STATUS_LABELS[provider.status]}</span>
        </div>
      </div>

      {provider.fetched_at && (
        <p className={provider.stale ? "text-xs text-warning-foreground" : "text-xs text-muted-foreground"}>
          {provider.stale ? "Last updated " : "Updated "}
          <time dateTime={provider.fetched_at}>{provider.fetched_at}</time>
        </p>
      )}

      {hint && <p className={hintClass(provider)}>{hint}</p>}

      {provider.windows.length > 0 && (
        <ul className="flex flex-col gap-3">
          {provider.windows.map((win) => {
            const percentText = formatPercentUsed(win.used_percent);
            const resetText = formatResetTime(win.resets_at, now);
            return (
              <li key={win.id} className="flex flex-col gap-1">
                <div className="flex items-baseline justify-between gap-2 text-sm">
                  <span className="font-medium">{win.label}</span>
                  <span className="font-medium tabular-nums">{percentText}</span>
                </div>
                <Progress
                  value={clampPercent(win.used_percent)}
                  aria-label={`${provider.label} ${win.label} quota`}
                  aria-valuetext={`${percentText}${provider.stale ? " (stale)" : ""}`}
                  indicatorClassName={quotaIndicatorClass(win.used_percent, provider.stale)}
                />
                {win.resets_at && resetText && (
                  <p className="text-xs text-muted-foreground">
                    Resets{" "}
                    <time dateTime={win.resets_at} title={win.resets_at}>
                      {resetText}
                    </time>
                  </p>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </article>
  );
}
