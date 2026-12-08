import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { ConfigHealth, TargetView } from "../api";

export type TargetsViewProps = {
  targets: TargetView[];
  config: ConfigHealth | null;
  loading: boolean;
  error: string | null;
  onNavigate: (path: string) => void;
};

const HEADINGS = ["Target", "Backend", "Model", "Health", "Breaker", "Active / Max", "Cooldown (s)", "Open until", "Probing"] as const;

const OPEN_UNTIL_FORMAT: Intl.DateTimeFormatOptions = {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
};

const yesNo = (value: boolean) => (value ? "Yes" : "No");

function formatOpenUntil(iso: string): string {
  const trimmed = iso.trim();
  if (!trimmed) return "-";
  const parsed = Date.parse(trimmed);
  if (!Number.isFinite(parsed)) return trimmed;
  return new Date(parsed).toLocaleString(undefined, OPEN_UNTIL_FORMAT);
}

function targetAttentionRank(target: TargetView): number {
  if (!target.healthy || target.breaker_state === "open") return 0;
  if (target.breaker_state !== "closed") return 1;
  return 2;
}

function breakerDotClass(state: string): string {
  if (state === "closed") return "bg-success";
  if (state === "open") return "bg-destructive";
  return "bg-warning";
}

function rowAttention(target: TargetView): { tone: "error" | "warning" | "normal"; className: string } {
  const rank = targetAttentionRank(target);
  if (rank === 0) return { tone: "error", className: "border-l-4 border-l-destructive" };
  if (rank === 1) return { tone: "warning", className: "border-l-4 border-l-warning" };
  return { tone: "normal", className: "border-l-4 border-l-transparent" };
}

function sortTargets(targets: readonly TargetView[]): TargetView[] {
  return [...targets].sort((a, b) => targetAttentionRank(a) - targetAttentionRank(b) || a.backend.localeCompare(b.backend) || a.id.localeCompare(b.id));
}

function ConfigurationSection({ config }: { config: ConfigHealth }) {
  return (
    <section aria-label="Configuration" className="flex flex-col gap-2">
      <h2 className="text-xl font-semibold tracking-tight">Configuration</h2>
      {config.valid ? (
        <p className="text-sm text-muted-foreground">
          Configuration is valid. Source: {config.source_path}. Revision: {config.revision}.
        </p>
      ) : (
        <div className="callout callout-error" role="alert">
          <h3 className="font-semibold">Configuration error</h3>
          <p>{config.latest_error || "Configuration is not loaded."}</p>
          <p>Source: {config.source_path}</p>
        </div>
      )}
    </section>
  );
}

export function TargetsView({ targets, config, loading, error, onNavigate }: TargetsViewProps) {
  const hasData = config !== null || targets.length > 0;
  const orderedTargets = sortTargets(targets);
  const healthyCount = targets.filter((target) => target.healthy).length;
  const summary = `${targets.length === 1 ? "1 target" : `${targets.length} targets`}, ${healthyCount} healthy`;

  return (
    <main className="mx-auto flex max-w-[1600px] flex-col gap-6 p-6">
      <header className="flex items-center justify-between">
        <h1 className="text-2xl font-semibold tracking-tight">Targets</h1>
        <Button variant="secondary" onClick={() => onNavigate("/dashboard/jobs")}>
          Back to console
        </Button>
      </header>
      {error && (
        <div className="callout callout-error" role="alert">
          {hasData ? `Refresh failed: ${error}` : error}
        </div>
      )}
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading targets…
        </p>
      )}
      {(!loading || hasData) && config && <ConfigurationSection config={config} />}
      {!loading && !error && targets.length === 0 && <p className="text-sm text-muted-foreground">No targets configured.</p>}
      {(!loading || hasData) && targets.length > 0 && (
        <section className="flex flex-col gap-3">
          <div className="flex flex-wrap items-baseline justify-between gap-2">
            <h2 className="text-xl font-semibold tracking-tight">Target list</h2>
            <p className="text-sm text-muted-foreground tabular-nums">{summary}</p>
          </div>
          <div className="max-h-[70vh] overflow-auto rounded-lg bg-card shadow-card">
            <table aria-label="Targets" className="w-full border-collapse text-left text-sm">
              <thead className="sticky top-0 z-10 bg-card text-muted-foreground">
                <tr className="border-l-4 border-l-transparent">
                  {HEADINGS.map((heading) => (
                    <th key={heading} scope="col" className="bg-card px-3 py-2.5 font-medium whitespace-nowrap">
                      {heading}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {orderedTargets.map((target) => {
                  const attention = rowAttention(target);
                  const openUntil = target.circuit_open_until.trim();
                  return (
                    <tr key={target.id} data-attention={attention.tone} className={cn("border-t border-border", attention.className)}>
                      <th scope="row" className="px-3 py-2.5 font-semibold whitespace-nowrap text-foreground">
                        {target.id}
                      </th>
                      <td className="px-3 py-2.5 whitespace-nowrap">{target.backend}</td>
                      <td className="px-3 py-2.5 whitespace-nowrap">{target.model || "-"}</td>
                      <td className="px-3 py-2.5 whitespace-nowrap">
                        <span className="inline-flex items-center gap-1.5">
                          <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", target.healthy ? "bg-success" : "bg-destructive")} />
                          <span>{target.healthy ? "Healthy" : "Unhealthy"}</span>
                        </span>
                      </td>
                      <td className="px-3 py-2.5 whitespace-nowrap">
                        <span className="inline-flex items-center gap-1.5">
                          <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", breakerDotClass(target.breaker_state))} />
                          <span>{target.breaker_state.replaceAll("_", " ")}</span>
                        </span>
                      </td>
                      <td className="px-3 py-2.5 tabular-nums whitespace-nowrap">
                        {target.active}/{target.max_concurrency}
                      </td>
                      <td className="px-3 py-2.5 tabular-nums whitespace-nowrap">{target.cooldown_s.toLocaleString()}</td>
                      <td className="px-3 py-2.5 tabular-nums whitespace-nowrap">
                        {openUntil ? (
                          <time dateTime={openUntil} title={openUntil}>
                            {formatOpenUntil(openUntil)}
                          </time>
                        ) : (
                          "-"
                        )}
                      </td>
                      <td className="px-3 py-2.5 whitespace-nowrap">{yesNo(target.probing)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </section>
      )}
    </main>
  );
}
