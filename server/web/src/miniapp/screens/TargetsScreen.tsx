import { cn } from "@/lib/utils";
import type { TargetsResponse, TargetView } from "../../api";
import { ErrorBanner } from "../ErrorBanner";

export type TargetsScreenProps = {
  targets: TargetsResponse | null;
  loading: boolean;
  error: unknown;
};

const OPEN_UNTIL_FORMAT: Intl.DateTimeFormatOptions = {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
};

function targetAttentionRank(target: TargetView): number {
  if (!target.healthy || target.breaker_state === "open") return 0;
  if (target.breaker_state !== "closed") return 1;
  return 2;
}

function sortTargets(targets: readonly TargetView[]): TargetView[] {
  return [...targets].sort((a, b) => targetAttentionRank(a) - targetAttentionRank(b) || a.backend.localeCompare(b.backend) || a.id.localeCompare(b.id));
}

function formatOpenUntil(iso: string): string {
  const trimmed = iso.trim();
  if (!trimmed) return "";
  const parsed = Date.parse(trimmed);
  if (!Number.isFinite(parsed)) return trimmed;
  return new Date(parsed).toLocaleString(undefined, OPEN_UNTIL_FORMAT);
}

function breakerBadgeClass(state: string): string {
  if (state === "closed") return "bg-success/12 text-success";
  if (state === "open") return "bg-error-surface text-error-foreground";
  return "bg-warning-surface text-warning-foreground";
}

export function TargetsScreen({ targets, loading, error }: TargetsScreenProps) {
  const list = targets?.targets ?? [];
  const config = targets?.config ?? null;
  const ordered = sortTargets(list);
  const healthyCount = list.filter((target) => target.healthy).length;
  const summary = `${list.length === 1 ? "1 target" : `${list.length} targets`}, ${healthyCount} healthy`;

  return (
    <div className="flex flex-col gap-4">
      <ErrorBanner error={error} hasData={targets !== null} />

      {loading && !targets && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading targets…
        </p>
      )}

      {config && (
        <section aria-labelledby="miniapp-config-heading" className="flex flex-col gap-2 rounded-lg bg-card p-4 shadow-card">
          <div className="flex items-center justify-between gap-2">
            <h2 id="miniapp-config-heading" className="text-base font-semibold tracking-tight">
              Configuration
            </h2>
            <span className={cn("rounded-full px-2 py-0.5 text-xs font-medium", config.valid ? "bg-success/12 text-success" : "bg-error-surface text-error-foreground")}>
              {config.valid ? "Valid" : "Invalid"}
            </span>
          </div>
          {!config.valid && (
            <div role="alert" className="callout callout-error">
              {config.latest_error || "Configuration is not loaded."}
            </div>
          )}
          <dl className="grid grid-cols-[max-content_1fr] gap-x-3 gap-y-1 text-xs">
            <dt className="text-muted-foreground">Source</dt>
            <dd className="min-w-0 break-all text-foreground">{config.source_path || "-"}</dd>
            <dt className="text-muted-foreground">Revision</dt>
            <dd className="min-w-0 break-all font-mono text-foreground">{config.revision || "-"}</dd>
            {!config.valid && config.last_known_good_revision && (
              <>
                <dt className="text-muted-foreground">Last valid</dt>
                <dd className="min-w-0 break-all font-mono text-foreground">{config.last_known_good_revision}</dd>
              </>
            )}
          </dl>
        </section>
      )}

      {targets && (
        <section aria-labelledby="miniapp-targets-heading" className="flex flex-col gap-2.5">
          <div className="flex items-baseline justify-between gap-2">
            <h2 id="miniapp-targets-heading" className="text-base font-semibold tracking-tight">
              Targets
            </h2>
            <p className="text-xs text-muted-foreground tabular-nums">{summary}</p>
          </div>

          {ordered.length === 0 ? (
            <p className="text-sm text-muted-foreground">No targets configured.</p>
          ) : (
            <ul aria-label="Target list" className="flex flex-col gap-2.5">
              {ordered.map((target) => {
                const rank = targetAttentionRank(target);
                const borderClass = rank === 0 ? "border-l-4 border-l-destructive" : rank === 1 ? "border-l-4 border-l-warning" : "border-l-4 border-l-success";
                const openUntil = formatOpenUntil(target.circuit_open_until);

                return (
                  <li key={target.id} className={cn("flex flex-col gap-1.5 rounded-lg bg-card p-3.5 shadow-card", borderClass)}>
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-sm font-semibold text-foreground">{target.id}</span>
                      <div className="flex shrink-0 items-center gap-1.5">
                        {target.probing && <span className="rounded-full bg-primary/12 px-2 py-0.5 text-[11px] font-medium text-primary">Probing</span>}
                        <span
                          className={cn("rounded-full px-2 py-0.5 text-xs font-medium", target.healthy ? "bg-success/12 text-success" : "bg-error-surface text-error-foreground")}
                        >
                          {target.healthy ? "Healthy" : "Unhealthy"}
                        </span>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                      <span className="truncate">
                        {target.backend} · {target.model || "-"}
                      </span>
                      <span className="shrink-0 tabular-nums">
                        {target.active}/{target.max_concurrency} active
                      </span>
                    </div>

                    <div className="flex flex-wrap items-center gap-2 text-xs">
                      <span className={cn("rounded-sm px-1.5 py-0.5 font-medium", breakerBadgeClass(target.breaker_state))}>
                        Breaker: {target.breaker_state.replaceAll("_", " ")}
                      </span>
                      {target.cooldown_s > 0 && <span className="text-muted-foreground tabular-nums">Cooldown {target.cooldown_s.toLocaleString()}s</span>}
                      {openUntil && (
                        <span className="text-muted-foreground tabular-nums">
                          Open until <time dateTime={target.circuit_open_until}>{openUntil}</time>
                        </span>
                      )}
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </section>
      )}
    </div>
  );
}
