import { useEffect, useState } from "react";
import { Progress } from "@/components/ui/progress";
import { isTerminalJobState, type JobDetail } from "../api";
import type { RunStats, TranscriptRow } from "../transcript/reduce";

export type JobProgressProps = {
  detail: Pick<JobDetail, "state" | "started_at" | "finished_at" | "timeout_s" | "target_count">;
  stats: RunStats | null;
};

const TICK_MS = 1000;
const BRIEF_LIMIT = 80;
const BRIEF_KEYS = ["description", "command", "file_path", "path", "pattern", "url", "query"] as const;

const pad = (n: number) => String(n).padStart(2, "0");
const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));
const positive = (value: number | null | undefined): value is number => typeof value === "number" && Number.isFinite(value) && value > 0;
const reported = (value: number | null | undefined): value is number => typeof value === "number" && Number.isFinite(value);

function formatDuration(ms: number): string {
  const total = Math.floor(ms / 1000);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  if (hours > 0) return `${hours}h ${pad(minutes)}m`;
  if (minutes > 0) return `${minutes}m ${pad(total % 60)}s`;
  return `${total}s`;
}

const formatCount = (n: number) => n.toLocaleString("en-US");
const formatUsd = (n: number) => n.toLocaleString("en-US", { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 4 });

/** A short activity for a running tool; never the whole raw command. */
function briefInput(input: unknown): string {
  const pick = (text: string) => {
    const line = (text.split("\n")[0] ?? "").trim();
    return line.length > BRIEF_LIMIT ? `${line.slice(0, BRIEF_LIMIT)}…` : line;
  };
  if (typeof input === "string") return pick(input);
  if (input && typeof input === "object") {
    for (const key of BRIEF_KEYS) {
      const value = (input as Record<string, unknown>)[key];
      if (typeof value === "string" && value) return pick(value);
    }
  }
  return "";
}

function stepLabel(step: TranscriptRow | null): string {
  if (!step) return "Working";
  if (step.kind === "thinking") return "Thinking";
  if (step.kind === "assistant") return "Responding";
  const detail = briefInput(step.input);
  return detail ? `Running ${step.text}: ${detail}` : `Running ${step.text}`;
}

/** Current time, ticking once per second only while `active` and the document is visible. */
function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    let timer: ReturnType<typeof setInterval> | null = null;
    const stop = () => {
      if (timer !== null) clearInterval(timer);
      timer = null;
    };
    const sync = () => {
      stop();
      if (document.visibilityState === "hidden") return;
      setNow(Date.now());
      timer = setInterval(() => setNow(Date.now()), TICK_MS);
    };
    sync();
    document.addEventListener("visibilitychange", sync);
    return () => {
      document.removeEventListener("visibilitychange", sync);
      stop();
    };
  }, [active]);
  return now;
}

function Stat({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-1.5">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-medium tabular-nums">{value}</dd>
    </div>
  );
}

export function JobProgress({ detail, stats }: JobProgressProps) {
  const terminal = isTerminalJobState(detail.state);
  const startedAt = detail.started_at ? Date.parse(detail.started_at) : Number.NaN;
  const finishedAt = detail.finished_at ? Date.parse(detail.finished_at) : Number.NaN;
  const running = !terminal && Number.isFinite(startedAt);
  const now = useNow(running);

  const end = terminal ? finishedAt : now;
  const elapsedMs = Number.isFinite(startedAt) && Number.isFinite(end) ? Math.max(0, end - startedAt) : null;
  const elapsed = elapsedMs === null ? null : formatDuration(elapsedMs);
  const timeoutMs = positive(detail.timeout_s) ? detail.timeout_s * 1000 : null;

  const telemetry = stats?.telemetry ?? null;
  const contextPercent =
    telemetry && positive(telemetry.context_window) && reported(telemetry.context_used) ? clamp((telemetry.context_used / telemetry.context_window) * 100, 0, 100) : null;
  const tokens: [string, number | null | undefined][] = [
    ["Input", telemetry?.input],
    ["Output", telemetry?.output],
    ["Cache read", telemetry?.cache_read],
    ["Cache write", telemetry?.cache_write],
  ];
  const cost = stats ? (stats.totalCostUsd ?? stats.costUsd) : null;
  const turns = stats ? (stats.numTurns ?? stats.turnCount) : null;

  return (
    <section aria-label="Job progress" className="flex flex-col gap-2 rounded-md bg-muted/50 p-3 text-sm">
      {running && (
        <div className="flex flex-col gap-1.5">
          <p role="status" className="truncate">
            {stepLabel(stats?.currentStep ?? null)}
          </p>
          <Progress value={null} aria-label="Execution progress" data-shimmer className="progress-shimmer" />
        </div>
      )}
      {elapsed !== null && (
        <div className="flex flex-col gap-1.5">
          <p>
            <span className="text-muted-foreground">Elapsed </span>
            <span className="font-medium tabular-nums">{elapsed}</span>
            {timeoutMs !== null && <span className="text-muted-foreground"> of {formatDuration(timeoutMs)} timeout</span>}
          </p>
          {elapsedMs !== null && timeoutMs !== null && (
            <Progress
              value={clamp((elapsedMs / timeoutMs) * 100, 0, 100)}
              aria-label="Elapsed against timeout"
              aria-valuetext={`${elapsed} of ${formatDuration(timeoutMs)}`}
              className="max-w-sm"
            />
          )}
        </div>
      )}
      {contextPercent !== null && (
        <div className="flex max-w-sm flex-col gap-1.5">
          <p className="text-muted-foreground">Context {Math.round(contextPercent)}%</p>
          <Progress value={contextPercent} aria-label="Context window" aria-valuetext={`${Math.round(contextPercent)}% of context used`} />
        </div>
      )}
      {stats && (
        <dl className="flex flex-wrap gap-x-4 gap-y-1">
          <Stat label="Tools" value={formatCount(stats.toolCount)} />
          {turns !== null && <Stat label="Turns" value={formatCount(turns)} />}
          {stats.attempt !== null && <Stat label="Attempt" value={formatCount(stats.attempt)} />}
          {positive(detail.target_count) && <Stat label="Targets" value={formatCount(detail.target_count)} />}
          {tokens.map(([label, value]) => reported(value) && <Stat key={label} label={label} value={formatCount(value)} />)}
          {reported(cost) && <Stat label="Cost" value={formatUsd(cost)} />}
        </dl>
      )}
    </section>
  );
}
