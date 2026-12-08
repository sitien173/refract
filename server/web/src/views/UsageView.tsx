import { Progress } from "@/components/ui/progress";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type { ProviderQuota, QuotaStatus, Quotas, Stats, TokenTotals } from "../api";
import { clampPercent, formatPercent, formatResetTime, providerHint, QUOTA_STATUS_LABELS, quotaIndicatorClass } from "../components/QuotaStrip";
import { useStats } from "../hooks/queries";
import { USAGE_DAYS, type UsageDays } from "../router";

const DAY_OPTIONS: { value: string; label: string }[] = USAGE_DAYS.map((value) => ({
  value: String(value),
  label: value === 1 ? "1 day" : `${value} days`,
}));

const formatCount = (value: number) => value.toLocaleString("en-US");
const formatRatio = (ratio: number) => `${clampPercent(ratio * 100).toFixed(1)}%`;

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

function summarizeTokens(tokens: Stats["tokens"]): TokenTotals {
  const source = Object.keys(tokens.by_backend).length > 0 ? tokens.by_backend : Object.keys(tokens.by_model).length > 0 ? tokens.by_model : tokens.by_target;
  let input = 0;
  let uncached_input = 0;
  let output = 0;
  let cache_read = 0;
  let cache_write = 0;
  let jobs = 0;
  for (const row of Object.values(source)) {
    input += row.input;
    uncached_input += row.uncached_input;
    output += row.output;
    cache_read += row.cache_read;
    cache_write += row.cache_write;
    jobs += row.jobs;
  }
  const cacheDenominator = uncached_input + cache_read;
  return {
    input,
    uncached_input,
    output,
    cache_read,
    cache_write,
    jobs,
    cache_hit_ratio: cacheDenominator > 0 ? cache_read / cacheDenominator : 0,
  };
}

function ProviderCard({ provider, now }: { provider: ProviderQuota; now?: number }) {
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
            const percentText = formatPercent(win.used_percent);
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
                  aria-valuetext={`${percentText} used${provider.stale ? " (stale)" : ""}`}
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

function TokenTotalCard({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex flex-col gap-1 rounded-lg bg-card p-4 shadow-card">
      <dt className="text-xs font-medium text-muted-foreground">{label}</dt>
      <dd className="text-xl font-semibold tracking-tight tabular-nums">{value}</dd>
    </div>
  );
}

function TokenTable({ ariaLabel, rows }: { ariaLabel: string; rows: Record<string, TokenTotals> }) {
  const sorted = Object.entries(rows).sort((a, b) => b[1].jobs - a[1].jobs || a[0].localeCompare(b[0]));

  return (
    <div className="overflow-x-auto rounded-lg bg-card shadow-card">
      <table aria-label={ariaLabel} className="w-full text-left text-sm">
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
          {sorted.map(([name, row]) => {
            const ratioText = formatRatio(row.cache_hit_ratio);
            return (
              <tr key={name} className="border-t border-border">
                <td className="p-3 font-medium">{name}</td>
                <td className="p-3 tabular-nums">{formatCount(row.jobs)}</td>
                <td className="p-3 tabular-nums">{formatCount(row.uncached_input)}</td>
                <td className="p-3 tabular-nums">{formatCount(row.output)}</td>
                <td className="p-3 tabular-nums">{formatCount(row.cache_read)}</td>
                <td className="p-3 tabular-nums">{formatCount(row.cache_write)}</td>
                <td className="p-3">
                  <div className="flex items-center gap-2">
                    <Progress value={Math.round(clampPercent(row.cache_hit_ratio * 100))} aria-label={`Cache hit ratio for ${name}`} aria-valuetext={ratioText} className="w-24" />
                    <span className="tabular-nums">{ratioText}</span>
                  </div>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

export type UsageViewProps = {
  days: UsageDays;
  onDaysChange: (days: UsageDays) => void;
  quotas: Quotas | null;
  quotasLoading?: boolean;
  quotasError?: string | null;
  loadStats?: (days: number, tzOffsetMinutes: number, signal?: AbortSignal) => Promise<Stats>;
  now?: number;
};

export function UsageView({ days, onDaysChange, quotas, quotasLoading, quotasError, loadStats, now }: UsageViewProps) {
  const statsQuery = useStats(days, loadStats ? { load: loadStats } : undefined);
  const stats = statsQuery.data ?? null;
  const statsError = statsQuery.error instanceof Error ? statsQuery.error.message : statsQuery.error ? "Unable to load token usage." : null;
  const hasTokens = Boolean(
    stats && (Object.keys(stats.tokens.by_backend).length > 0 || Object.keys(stats.tokens.by_model).length > 0 || Object.keys(stats.tokens.by_target).length > 0),
  );
  const totals = stats && hasTokens ? summarizeTokens(stats.tokens) : null;

  return (
    <section aria-label="Usage" className="flex flex-col gap-6">
      <section aria-label="Provider quotas" className="flex flex-col gap-3">
        <h2 className="text-xl font-semibold tracking-tight">Provider quotas</h2>
        {quotasError && !quotas && (
          <div role="alert" className="callout callout-error">
            {quotasError}
          </div>
        )}
        {quotasError && quotas && (
          <div role="status" className="callout callout-warning">
            Showing last loaded quotas. Refreshing failed: {quotasError}
          </div>
        )}
        {quotasLoading && !quotas && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading quotas…
          </p>
        )}
        {quotas && quotas.providers.length === 0 && <p className="text-sm text-muted-foreground">No quota providers configured.</p>}
        {quotas && quotas.providers.length > 0 && (
          <div className="grid gap-4 md:grid-cols-3">
            {quotas.providers.map((provider) => (
              <ProviderCard key={provider.id} provider={provider} now={now} />
            ))}
          </div>
        )}
      </section>

      <section aria-label="Token usage" className="flex flex-col gap-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h2 className="text-xl font-semibold tracking-tight">Token usage</h2>
          <Select
            items={DAY_OPTIONS}
            value={String(days)}
            onValueChange={(value) => {
              const parsed = USAGE_DAYS.find((option) => String(option) === value);
              if (parsed) onDaysChange(parsed);
            }}
          >
            <SelectTrigger aria-label="Time window">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {DAY_OPTIONS.map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        {statsError && !stats && (
          <div role="alert" className="callout callout-error">
            {statsError}
          </div>
        )}
        {statsError && stats && (
          <div role="status" className="callout callout-warning">
            Showing last loaded token usage. Refreshing failed: {statsError}
          </div>
        )}
        {statsQuery.isPending && !stats && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading token usage…
          </p>
        )}
        {stats && !hasTokens && <p className="text-sm text-muted-foreground">No token usage in this window.</p>}
        {stats && totals && (
          <>
            <dl aria-label="Token totals" className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-6">
              <TokenTotalCard label="Jobs" value={formatCount(totals.jobs)} />
              <TokenTotalCard label="Uncached input" value={formatCount(totals.uncached_input)} />
              <TokenTotalCard label="Output" value={formatCount(totals.output)} />
              <TokenTotalCard label="Cache read" value={formatCount(totals.cache_read)} />
              <TokenTotalCard label="Cache write" value={formatCount(totals.cache_write)} />
              <TokenTotalCard label="Cache hit ratio" value={formatRatio(totals.cache_hit_ratio)} />
            </dl>
            <Tabs defaultValue="backend">
              <TabsList aria-label="Token breakdowns">
                <TabsTrigger value="backend">By backend</TabsTrigger>
                <TabsTrigger value="model">By model</TabsTrigger>
                <TabsTrigger value="target">By target</TabsTrigger>
              </TabsList>
              <TabsContent value="backend" aria-label="By backend">
                <TokenTable ariaLabel="Tokens by backend" rows={stats.tokens.by_backend} />
              </TabsContent>
              <TabsContent value="model" aria-label="By model">
                <TokenTable ariaLabel="Tokens by model" rows={stats.tokens.by_model} />
              </TabsContent>
              <TabsContent value="target" aria-label="By target">
                <TokenTable ariaLabel="Tokens by target" rows={stats.tokens.by_target} />
              </TabsContent>
            </Tabs>
          </>
        )}
      </section>
    </section>
  );
}
