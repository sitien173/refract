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

const yesNo = (value: boolean) => (value ? "Yes" : "No");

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

function cardAccentClass(target: TargetView): string {
  const rank = targetAttentionRank(target);
  if (rank === 0) return "ring-1 ring-destructive/30";
  if (rank === 1) return "ring-1 ring-warning/30";
  return "";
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

function TargetCard({ target }: { target: TargetView }) {
  return (
    <article className={cn("flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card", cardAccentClass(target))}>
      <h4 className="text-lg font-semibold tracking-tight">{target.id}</h4>
      <dl className="grid grid-cols-[max-content_1fr] gap-x-6 gap-y-1.5 text-sm [&>dt]:text-muted-foreground">
        <dt>Backend</dt>
        <dd>{target.backend}</dd>
        <dt>Model</dt>
        <dd>{target.model}</dd>
        <dt>Health</dt>
        <dd className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", target.healthy ? "bg-success" : "bg-destructive")} />
          <span>{target.healthy ? "Healthy" : "Unhealthy"}</span>
        </dd>
        <dt>Breaker state</dt>
        <dd className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className={cn("size-2 shrink-0 rounded-full", breakerDotClass(target.breaker_state))} />
          <span>{target.breaker_state.replaceAll("_", " ")}</span>
        </dd>
        <dt>Concurrency</dt>
        <dd className="tabular-nums">
          {target.active}/{target.max_concurrency}
        </dd>
        <dt>Open until</dt>
        <dd>{target.circuit_open_until || "Not open"}</dd>
        <dt>Cooldown</dt>
        <dd className="tabular-nums">{target.cooldown_s} s</dd>
        <dt>Probing</dt>
        <dd>{yesNo(target.probing)}</dd>
      </dl>
    </article>
  );
}

type BackendGroup = {
  backend: string;
  targets: TargetView[];
  healthyCount: number;
  attentionRank: number;
};

function groupTargetsByBackend(targets: readonly TargetView[]): BackendGroup[] {
  const map = new Map<string, BackendGroup>();
  for (const t of targets) {
    let group = map.get(t.backend);
    if (!group) {
      group = { backend: t.backend, targets: [], healthyCount: 0, attentionRank: 2 };
      map.set(t.backend, group);
    }
    group.targets.push(t);
    if (t.healthy) {
      group.healthyCount += 1;
    }
    group.attentionRank = Math.min(group.attentionRank, targetAttentionRank(t));
  }
  for (const group of map.values()) {
    group.targets.sort((a, b) => targetAttentionRank(a) - targetAttentionRank(b) || a.id.localeCompare(b.id));
  }
  return [...map.values()].sort((a, b) => a.attentionRank - b.attentionRank || a.backend.localeCompare(b.backend));
}

export function TargetsView({ targets, config, loading, error, onNavigate }: TargetsViewProps) {
  const hasData = config !== null || targets.length > 0;

  return (
    <main className="mx-auto flex max-w-4xl flex-col gap-4 p-6">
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
        <section aria-label="Targets" className="flex flex-col gap-6">
          <h2 className="text-xl font-semibold tracking-tight">Targets</h2>
          <div className="flex flex-col gap-6">
            {groupTargetsByBackend(targets).map((group, index) => {
              const headingId = `backend-${index}-heading`;
              const countText = group.targets.length === 1 ? "1 target" : `${group.targets.length} targets`;
              return (
                <section key={group.backend} aria-labelledby={headingId} className="flex flex-col gap-3">
                  <h3 id={headingId} className="text-lg font-semibold tracking-tight">
                    {group.backend} · {countText} · {group.healthyCount} healthy
                  </h3>
                  <div className="grid gap-3 sm:grid-cols-2">
                    {group.targets.map((target) => (
                      <TargetCard key={target.id} target={target} />
                    ))}
                  </div>
                </section>
              );
            })}
          </div>
        </section>
      )}
    </main>
  );
}
