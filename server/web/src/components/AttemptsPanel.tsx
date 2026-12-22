import { cn } from "@/lib/utils";
import type { Attempt } from "../api";
import { abbreviateId, formatReasoning, jobStateTone } from "../lib/jobs";

export type AttemptsPanelProps = {
  attempts: readonly Attempt[] | null | undefined;
};

const HEADINGS = [
  "Seq",
  "Reason",
  "Target",
  "Backend",
  "Model",
  "Reasoning",
  "State",
  "Failure kind",
  "Start time",
  "Duration",
  "Input",
  "Output",
  "Cache read",
  "Cache write",
  "Replay safe",
] as const;

const START_TIME_FORMAT: Intl.DateTimeFormatOptions = {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
};

function formatStartTime(iso: string): string {
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) return iso;
  return new Date(parsed).toLocaleString(undefined, START_TIME_FORMAT);
}

function formatToken(value: number | null | undefined): string {
  return typeof value === "number" && Number.isFinite(value) ? value.toLocaleString() : "-";
}

function formatDuration(durationMs: number | null | undefined): string {
  if (typeof durationMs !== "number" || !Number.isFinite(durationMs)) return "-";
  if (durationMs < 1000) return `${durationMs.toLocaleString()} ms`;
  return `${(durationMs / 1000).toLocaleString(undefined, { minimumFractionDigits: 1, maximumFractionDigits: 1 })} s`;
}

function stateDotClass(state: string): string {
  switch (jobStateTone(state)) {
    case "success":
      return "bg-success";
    case "destructive":
      return "bg-destructive";
    case "warning":
      return "bg-warning";
    case "primary":
      return "bg-primary";
    case "muted":
      return "bg-muted-foreground";
  }
}

export function AttemptsPanel({ attempts }: AttemptsPanelProps) {
  if (!attempts || attempts.length === 0) {
    return <p className="text-sm text-muted-foreground">No attempts recorded.</p>;
  }

  // The Session column appears once any attempt recorded a worker session; a fresh-session retry can start a new one.
  const showSession = attempts.some((attempt) => attempt.backend_session_id);
  const headings: readonly string[] = showSession ? [...HEADINGS.slice(0, 4), "Session", ...HEADINGS.slice(4)] : HEADINGS;

  return (
    <div className="flex flex-col gap-3">
      <ol aria-label="Failover chain" className="flex flex-wrap items-center gap-1.5 text-sm">
        {attempts.map((attempt, index) => (
          <li key={attempt.seq} className="inline-flex items-center gap-1.5">
            {index > 0 && (
              <span aria-hidden="true" className="text-muted-foreground">
                →
              </span>
            )}
            <span className="rounded-md bg-muted px-2 py-0.5">
              <span className="text-muted-foreground">{attempt.reason}:</span> <span className="font-medium">{attempt.target}</span>
            </span>
          </li>
        ))}
      </ol>
      <div className="overflow-x-auto rounded-lg bg-card shadow-card">
        <table aria-label="Job attempts" className="w-full text-left text-xs">
          <thead className="text-muted-foreground">
            <tr>
              {headings.map((heading) => (
                <th key={heading} scope="col" className="px-1.5 py-2 font-medium whitespace-nowrap">
                  {heading}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {attempts.map((attempt) => (
              <tr key={attempt.seq} className="border-t border-border">
                <td className="px-1.5 py-2 tabular-nums">{attempt.seq.toLocaleString()}</td>
                <td className="px-1.5 py-2 whitespace-nowrap">{attempt.reason}</td>
                <td className="px-1.5 py-2 whitespace-nowrap">{attempt.target}</td>
                <td className="px-1.5 py-2 whitespace-nowrap">{attempt.backend || "-"}</td>
                {showSession ? (
                  <td className="px-1.5 py-2 font-mono whitespace-nowrap">
                    {attempt.backend_session_id ? <span title={attempt.backend_session_id}>{abbreviateId(attempt.backend_session_id)}</span> : null}
                  </td>
                ) : null}
                <td className="px-1.5 py-2 whitespace-nowrap">{attempt.model ?? "-"}</td>
                <td className="px-1.5 py-2 whitespace-nowrap">{formatReasoning(attempt.reasoning)}</td>
                <td className="px-1.5 py-2 whitespace-nowrap">
                  <span className="inline-flex items-center gap-1.5">
                    <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateDotClass(attempt.state))} />
                    <span>{attempt.state}</span>
                  </span>
                </td>
                <td className="px-1.5 py-2 whitespace-nowrap">{attempt.failure_kind ?? "-"}</td>
                <td className="px-1.5 py-2 tabular-nums whitespace-nowrap">
                  <time dateTime={attempt.started_at} title={attempt.started_at}>
                    {formatStartTime(attempt.started_at)}
                  </time>
                </td>
                <td className="px-1.5 py-2 tabular-nums whitespace-nowrap">{formatDuration(attempt.duration_ms)}</td>
                <td className="px-1.5 py-2 tabular-nums">{formatToken(attempt.tokens?.input)}</td>
                <td className="px-1.5 py-2 tabular-nums">{formatToken(attempt.tokens?.output)}</td>
                <td className="px-1.5 py-2 tabular-nums">{formatToken(attempt.tokens?.cache_read)}</td>
                <td className="px-1.5 py-2 tabular-nums">{formatToken(attempt.tokens?.cache_write)}</td>
                <td className="px-1.5 py-2 whitespace-nowrap">{attempt.replay_safe ? "Yes" : "No"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
