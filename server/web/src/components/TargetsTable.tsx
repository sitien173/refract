import { cn } from "@/lib/utils";
import type { ConfigHealth, TargetsResponse, TargetView } from "../api";
import { Panel } from "./dashboard/Panel";
import { StatPanel } from "./dashboard/StatPanel";

export type TargetsTableProps = {
  targets: TargetsResponse | null;
  loading: boolean;
  error: string | null;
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

function ConfigurationHealth({ config, error, loading }: { config: ConfigHealth | null; error: string | null; loading: boolean }) {
  return (
    <div className="flex flex-col gap-3">
      <StatPanel
        title="Configuration health"
        value={config?.valid ? "Valid" : "Not valid"}
        tone={config?.valid ? "success" : "error"}
        detail={config ? `Source: ${config.source_path} · Revision: ${config.revision}` : undefined}
        hasData={config !== null}
        error={error}
        loading={loading}
      />
      {config && !config.valid && (
        <div className="callout callout-error" role="alert">
          <h4 className="font-semibold">Configuration error</h4>
          <p>{config.latest_error || "Configuration is not loaded."}</p>
          <p className="break-all">Source: {config.source_path}</p>
        </div>
      )}
    </div>
  );
}

function TargetRows({ targets }: { targets: readonly TargetView[] }) {
  return (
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
          {sortTargets(targets).map((target) => {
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
  );
}

/** Configuration health stat panel and the target table, both fed by one targets response. */
export function TargetsTable({ targets, loading, error }: TargetsTableProps) {
  const list = targets?.targets ?? [];
  const healthyCount = list.filter((target) => target.healthy).length;
  const summary = `${list.length === 1 ? "1 target" : `${list.length} targets`}, ${healthyCount} healthy`;

  return (
    <div className="flex flex-col gap-3">
      <ConfigurationHealth config={targets?.config ?? null} error={error} loading={loading} />
      <Panel title="Target list" description={targets ? summary : undefined} error={error} hasData={targets !== null} loading={loading} loadingText="Loading targets…">
        {list.length === 0 ? <p className="text-sm text-muted-foreground">No targets configured.</p> : <TargetRows targets={list} />}
      </Panel>
    </div>
  );
}
