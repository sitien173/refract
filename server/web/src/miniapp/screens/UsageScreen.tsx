import { Button } from "@/components/ui/button";
import { type Quotas, STATS_DAYS, type StatsDays, type StatsResponse, type TokenTotals } from "../../api";
import { DailyChart, fillDays } from "../../components/DailyChart";
import { ProviderQuotaCard } from "../../components/ProviderQuotaCard";
import { fixed } from "../../lib/format";
import { ErrorBanner } from "../ErrorBanner";
import { formatMiniAppError } from "../errors";

export type UsageScreenProps = {
  days: StatsDays;
  onDaysChange: (days: StatsDays) => void;
  stats: StatsResponse | null;
  statsLoading: boolean;
  statsError: unknown;
  quotas: Quotas | null;
  quotasLoading: boolean;
  quotasError: unknown;
  nowMs?: number;
};

const percent = (ratio: number) => `${fixed(ratio * 100, 1)}%`;
const count = (value: number) => value.toLocaleString();

function KpiCard({ label, value, muted = false }: { label: string; value: string; muted?: boolean }) {
  return (
    <div className="flex flex-col gap-0.5 rounded-lg bg-card p-3 shadow-card">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className={muted ? "text-sm font-medium text-muted-foreground" : "text-xl font-semibold tracking-tight tabular-nums"}>{value}</dd>
    </div>
  );
}

function TokenBreakdown({ title, rows }: { title: string; rows: Record<string, TokenTotals> }) {
  const entries = Object.entries(rows);
  if (entries.length === 0) return null;
  return (
    <div className="flex flex-col gap-1.5">
      <h3 className="text-sm font-semibold tracking-tight text-muted-foreground">{title}</h3>
      <div className="overflow-x-auto rounded-lg bg-card shadow-card">
        <table aria-label={`Tokens ${title.toLowerCase()}`} className="w-full text-left text-xs">
          <thead className="text-muted-foreground">
            <tr>
              <th scope="col" className="px-2.5 py-2 font-medium">
                Name
              </th>
              <th scope="col" className="px-2.5 py-2 font-medium">
                Jobs
              </th>
              <th scope="col" className="px-2.5 py-2 font-medium">
                Input
              </th>
              <th scope="col" className="px-2.5 py-2 font-medium">
                Output
              </th>
              <th scope="col" className="px-2.5 py-2 font-medium">
                Cache
              </th>
            </tr>
          </thead>
          <tbody>
            {entries.map(([name, row]) => (
              <tr key={name} className="border-t border-border">
                <td className="px-2.5 py-2 font-medium">{name}</td>
                <td className="px-2.5 py-2 tabular-nums">{count(row.jobs)}</td>
                <td className="px-2.5 py-2 tabular-nums">{count(row.uncached_input)}</td>
                <td className="px-2.5 py-2 tabular-nums">{count(row.output)}</td>
                <td className="px-2.5 py-2 tabular-nums">{percent(row.cache_hit_ratio)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

export function UsageScreen({ days, onDaysChange, stats, statsLoading, statsError, quotas, quotasLoading, quotasError, nowMs }: UsageScreenProps) {
  const statsErrText = statsError ? formatMiniAppError(statsError) : null;
  const quotasErrText = quotasError ? formatMiniAppError(quotasError) : null;
  const showCombinedError = Boolean(statsErrText && quotasErrText && statsErrText === quotasErrText);

  const totalJobs = stats ? Object.values(stats.work_delegated.by_state).reduce((sum, value) => sum + value, 0) : 0;
  const succeeded = stats?.work_delegated.by_state.succeeded ?? 0;
  const failed = stats?.work_delegated.by_state.failed ?? 0;
  const hasFinished = succeeded + failed > 0;
  const failoverTotal = stats ? stats.failover_saves.skipped_targets + stats.failover_saves.retries : 0;
  const hasTokenData = stats ? stats.tokens.total.input + stats.tokens.total.cache_read > 0 : false;
  const tzOffset = -new Date().getTimezoneOffset() || 0;
  const chartDays = stats ? fillDays(stats.work_delegated.daily, stats.days, nowMs ?? Date.now(), tzOffset) : [];

  return (
    <div className="flex flex-col gap-5">
      {showCombinedError && <ErrorBanner error={statsError} hasData={stats !== null || quotas !== null} />}

      <section aria-labelledby="miniapp-quotas-heading" className="flex flex-col gap-2.5">
        <h2 id="miniapp-quotas-heading" className="text-base font-semibold tracking-tight">
          Provider quotas
        </h2>
        {!showCombinedError && <ErrorBanner error={quotasError} hasData={quotas !== null} />}
        {quotasLoading && !quotas && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading quotas…
          </p>
        )}
        {quotas && quotas.providers.length === 0 && <p className="text-sm text-muted-foreground">No quota providers configured.</p>}
        {quotas && quotas.providers.length > 0 && (
          <div className="flex flex-col gap-2.5">
            {quotas.providers.map((provider) => (
              <ProviderQuotaCard key={provider.id} provider={provider} now={nowMs} />
            ))}
          </div>
        )}
      </section>

      <section aria-labelledby="miniapp-stats-heading" className="flex flex-col gap-3">
        <h2 id="miniapp-stats-heading" className="text-base font-semibold tracking-tight">
          Usage stats
        </h2>
        <fieldset className="grid grid-cols-4 gap-1.5">
          <legend className="sr-only">Stats window</legend>
          {STATS_DAYS.map((value) => (
            <Button key={value} size="sm" variant={value === days ? "default" : "secondary"} aria-pressed={value === days} onClick={() => onDaysChange(value)}>
              {value === 1 ? "1 day" : `${value} days`}
            </Button>
          ))}
        </fieldset>

        {!showCombinedError && <ErrorBanner error={statsError} hasData={stats !== null} />}
        {statsLoading && !stats && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading usage stats…
          </p>
        )}

        {stats && (
          <>
            <dl aria-label="Usage totals" className="grid grid-cols-2 gap-2.5">
              <KpiCard label="Jobs finished" value={count(totalJobs)} />
              <KpiCard label="Success rate" value={hasFinished ? percent(stats.work_delegated.success_rate) : "No finished jobs"} muted={!hasFinished} />
              <KpiCard label="Succeeded / Failed" value={`${count(succeeded)} / ${count(failed)}`} />
              <KpiCard label="Worker hours" value={fixed(stats.work_delegated.worker_hours, 2)} />
              <KpiCard label="Failover saves" value={count(failoverTotal)} />
              <KpiCard label="Cache hit ratio" value={hasTokenData ? percent(stats.tokens.total.cache_hit_ratio) : "No token data"} muted={!hasTokenData} />
            </dl>

            <div className="rounded-lg bg-card p-3 shadow-card">
              <DailyChart key={stats.days} days={chartDays} windowDays={stats.days} />
            </div>

            <dl aria-label="Token totals" className="grid grid-cols-3 gap-2">
              <KpiCard label="Uncached in" value={count(stats.tokens.total.uncached_input)} />
              <KpiCard label="Output" value={count(stats.tokens.total.output)} />
              <KpiCard label="Cache read" value={count(stats.tokens.total.cache_read)} />
            </dl>

            <TokenBreakdown title="By model" rows={stats.tokens.by_model} />
            <TokenBreakdown title="By backend" rows={stats.tokens.by_backend} />
            <TokenBreakdown title="By target" rows={stats.tokens.by_target} />
          </>
        )}
      </section>
    </div>
  );
}
