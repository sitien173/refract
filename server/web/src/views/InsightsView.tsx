import { Button } from "@/components/ui/button";
import { STATS_DAYS, type StatsDays, type StatsResponse, type TokenTotals } from "../api";
import { DailyChart, fillDays, fixed } from "../components/DailyChart";

export type InsightsViewProps = {
  stats: StatsResponse | null;
  days: StatsDays;
  loading: boolean;
  error: string | null;
  onDaysChange: (days: StatsDays) => void;
  onNavigate: (path: string) => void;
};

const percent = (ratio: number) => `${fixed(ratio * 100, 1)}%`;
const count = (value: number) => value.toLocaleString();

function Kpi({ label, value, muted = false }: { label: string; value: string; muted?: boolean }) {
  return (
    <div className="flex flex-col gap-1 rounded-lg bg-card p-4 shadow-card">
      <dt className="text-sm text-muted-foreground">{label}</dt>
      <dd className={muted ? "text-base font-medium text-muted-foreground" : "text-2xl font-semibold tracking-tight tabular-nums"}>{value}</dd>
    </div>
  );
}

function KpiGrid({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <dl aria-label={label} className="grid grid-cols-2 gap-3 sm:grid-cols-4">
      {children}
    </dl>
  );
}

function SimpleTable({ label, headings, rows }: { label: string; headings: string[]; rows: string[][] }) {
  return (
    <div className="overflow-x-auto rounded-lg bg-card shadow-card">
      <table aria-label={label} className="w-full text-left text-sm">
        <thead className="text-muted-foreground">
          <tr>
            {headings.map((heading) => (
              <th key={heading} scope="col" className="p-3 font-medium">
                {heading}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((cells) => (
            <tr key={cells.slice(0, -1).join("/")} className="border-t border-border">
              {cells.map((cell, index) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: cells are positional and never reordered
                <td key={index} className={index === cells.length - 1 ? "p-3 tabular-nums" : "p-3"}>
                  {cell}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function JobBreakdown({ work }: { work: StatsResponse["work_delegated"] }) {
  const rows = work.breakdown.map((row) => [row.profile, row.agent, row.target, row.state, count(row.jobs)]);
  return (
    <div className="flex flex-col gap-3">
      <SimpleTable label="Jobs by profile, agent, target, and state" headings={["Profile", "Agent", "Target", "State", "Jobs"]} rows={rows} />
    </div>
  );
}

function WorkDelegated({ work, windowDays }: { work: StatsResponse["work_delegated"]; windowDays: number }) {
  const days = fillDays(work.daily, windowDays, Date.now(), -new Date().getTimezoneOffset() || 0);
  const total = Object.values(work.by_state).reduce((sum, value) => sum + value, 0);
  const succeeded = work.by_state.succeeded ?? 0;
  const failed = work.by_state.failed ?? 0;
  const hasFinishedOutcomes = succeeded + failed > 0;
  return (
    <section aria-label="Work delegated" className="flex flex-col gap-3">
      <h2 className="text-xl font-semibold tracking-tight">Work delegated</h2>
      <KpiGrid label="Work delegated totals">
        <Kpi label="Jobs finished" value={count(total)} />
        <Kpi label="Succeeded" value={count(succeeded)} />
        <Kpi label="Failed" value={count(failed)} />
        <Kpi label="Success rate" value={hasFinishedOutcomes ? percent(work.success_rate) : "No finished jobs"} muted={!hasFinishedOutcomes} />
        <Kpi label="Worker hours" value={fixed(work.worker_hours, 2)} />
      </KpiGrid>
      <DailyChart key={windowDays} days={days} windowDays={windowDays} />
      {total > 0 && <JobBreakdown work={work} />}
    </section>
  );
}

const ATTEMPT_REASONS = [
  ["initial", "Initial"],
  ["retry", "Retry"],
  ["fresh_session", "Fresh session"],
  ["fallback", "Fallback"],
  ["resume", "Resume"],
] as const;

function FailoverSaves({ saves }: { saves: StatsResponse["failover_saves"] }) {
  const unknown = [
    saves.unknown_skipped_targets > 0 && `${saves.unknown_skipped_targets} ${saves.unknown_skipped_targets === 1 ? "job" : "jobs"} (skipped targets)`,
    saves.unknown_attempts > 0 && `${saves.unknown_attempts} ${saves.unknown_attempts === 1 ? "job" : "jobs"} (attempts)`,
  ].filter(Boolean);
  const total = saves.skipped_targets + saves.retries;
  return (
    <section aria-label="Failover saves" className="flex flex-col gap-3">
      <h2 className="text-xl font-semibold tracking-tight">Failover saves</h2>
      <KpiGrid label="Failover saves totals">
        <Kpi label="Failover saves" value={count(total)} />
        <Kpi label="Jobs saved by skipping a target" value={count(saves.skipped_targets)} />
        <Kpi label="Jobs saved by a same-target retry" value={count(saves.retries)} />
      </KpiGrid>
      <KpiGrid label="Attempts by reason">
        {ATTEMPT_REASONS.map(([reason, label]) => (
          <Kpi key={reason} label={`${label} attempts`} value={count(saves.attempts_by_reason[reason] ?? 0)} />
        ))}
      </KpiGrid>
      {unknown.length > 0 && <p className="text-sm text-muted-foreground">Unknown for {unknown.join(" and ")}.</p>}
    </section>
  );
}

function TokenTable({ title, rows }: { title: string; rows: Record<string, TokenTotals> }) {
  return (
    <div className="flex flex-col gap-2">
      <h3 className="text-lg font-semibold tracking-tight">{title}</h3>
      <div className="overflow-x-auto rounded-lg bg-card shadow-card">
        <table aria-label={`Tokens ${title.toLowerCase()}`} className="w-full text-left text-sm">
          <thead className="text-muted-foreground">
            <tr>
              <th scope="col" className="p-3 font-medium">
                Name
              </th>
              <th scope="col" className="p-3 font-medium">
                Jobs
              </th>
              <th scope="col" className="p-3 font-medium">
                Uncached input
              </th>
              <th scope="col" className="p-3 font-medium">
                Output
              </th>
              <th scope="col" className="p-3 font-medium">
                Cache read
              </th>
              <th scope="col" className="p-3 font-medium">
                Cache write
              </th>
              <th scope="col" className="p-3 font-medium">
                Cache hit ratio
              </th>
            </tr>
          </thead>
          <tbody>
            {Object.entries(rows).map(([name, row]) => (
              <tr key={name} className="border-t border-border">
                <td className="p-3">{name}</td>
                <td className="p-3 tabular-nums">{count(row.jobs)}</td>
                <td className="p-3 tabular-nums">{count(row.uncached_input)}</td>
                <td className="p-3 tabular-nums">{count(row.output)}</td>
                <td className="p-3 tabular-nums">{count(row.cache_read)}</td>
                <td className="p-3 tabular-nums">{count(row.cache_write)}</td>
                <td className="p-3">
                  <div className="flex items-center gap-2">
                    {/* biome-ignore lint/a11y/useSemanticElements: a native <meter> cannot be styled as a plain CSS bar across browsers */}
                    <div
                      role="meter"
                      aria-label={`Cache hit ratio for ${name}`}
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-valuenow={Math.round(row.cache_hit_ratio * 100)}
                      className="h-2 w-24 overflow-hidden rounded-full bg-muted"
                    >
                      <div className="h-full bg-primary" style={{ width: `${row.cache_hit_ratio * 100}%` }} />
                    </div>
                    <span className="tabular-nums">{percent(row.cache_hit_ratio)}</span>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

function Tokens({ tokens }: { tokens: StatsResponse["tokens"] }) {
  const hasTokenData = tokens.total.input + tokens.total.cache_read > 0;
  const emptyTables = Object.keys(tokens.by_model).length === 0 && Object.keys(tokens.by_backend).length === 0 && Object.keys(tokens.by_target).length === 0;
  return (
    <section aria-label="Tokens" className="flex flex-col gap-3">
      <h2 className="text-xl font-semibold tracking-tight">Tokens</h2>
      <KpiGrid label="Token totals">
        <Kpi label="Cache hit ratio" value={hasTokenData ? percent(tokens.total.cache_hit_ratio) : "No token data"} muted={!hasTokenData} />
        <Kpi label="Uncached input" value={count(tokens.total.uncached_input)} />
        <Kpi label="Output" value={count(tokens.total.output)} />
        <Kpi label="Cache read" value={count(tokens.total.cache_read)} />
      </KpiGrid>
      {emptyTables ? (
        <p className="text-sm text-muted-foreground">No token usage in this window.</p>
      ) : (
        <>
          <TokenTable title="By model" rows={tokens.by_model} />
          <TokenTable title="By backend" rows={tokens.by_backend} />
          <TokenTable title="By target" rows={tokens.by_target} />
        </>
      )}
    </section>
  );
}

export function InsightsView({ stats, days, loading, error, onDaysChange, onNavigate }: InsightsViewProps) {
  const hasData = stats !== null;
  return (
    <main className="mx-auto flex max-w-4xl flex-col gap-6 p-6">
      <header className="flex items-center justify-between">
        <h1 className="text-2xl font-semibold tracking-tight">Insights</h1>
        <Button variant="secondary" onClick={() => onNavigate("/dashboard/jobs")}>
          Back to console
        </Button>
      </header>
      <fieldset className="flex items-center gap-2">
        <legend className="sr-only">Window</legend>
        {STATS_DAYS.map((value) => (
          <Button key={value} variant={value === days ? "default" : "secondary"} aria-pressed={value === days} onClick={() => onDaysChange(value)}>
            {value === 1 ? "1 day" : `${value} days`}
          </Button>
        ))}
      </fieldset>
      {error && (
        <div className="callout callout-error" role="alert">
          {hasData ? `Refresh failed: ${error}` : error}
        </div>
      )}
      {loading && !hasData && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading insights…
        </p>
      )}
      {stats && (
        <>
          <WorkDelegated work={stats.work_delegated} windowDays={stats.days} />
          <FailoverSaves saves={stats.failover_saves} />
          <Tokens tokens={stats.tokens} />
        </>
      )}
    </main>
  );
}
