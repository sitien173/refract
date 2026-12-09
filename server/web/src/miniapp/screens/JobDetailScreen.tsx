import { ArrowLeft } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { JobDetail } from "../../api";
import { AttemptsPanel } from "../../components/AttemptsPanel";
import { Markdown } from "../../components/Markdown";
import { StepsChecklist } from "../../components/StepsChecklist";
import { jobFailureKind, jobStateTone, pathFolderName, stateBadgeClass, stateDotClass } from "../../lib/jobs";
import { ErrorBanner } from "../ErrorBanner";

export type JobDetailScreenProps = {
  jobId: string;
  detail: JobDetail | null;
  loading: boolean;
  error: unknown;
  onBack: () => void;
};

function formatDuration(durationMs: number | null | undefined): string {
  if (typeof durationMs !== "number" || !Number.isFinite(durationMs)) return "-";
  if (durationMs < 1000) return `${durationMs.toLocaleString()} ms`;
  return `${(durationMs / 1000).toLocaleString(undefined, { minimumFractionDigits: 1, maximumFractionDigits: 1 })} s`;
}

function metadataEntries(detail: JobDetail): [string, string][] {
  const entries: [string, string | null | undefined][] = [
    ["Agent", detail.agent],
    ["Target", detail.target],
    ["Model", detail.result.model],
    ["Profile", detail.profile],
    ["Project", detail.project_root ? pathFolderName(detail.project_root) : null],
    ["Duration", detail.result.duration_ms !== null ? formatDuration(detail.result.duration_ms) : null],
    ["Created", detail.created_at],
    ["Started", detail.started_at],
    ["Finished", detail.finished_at],
  ];
  return entries.filter((entry): entry is [string, string] => Boolean(entry[1]));
}

export function JobDetailScreen({ jobId, detail, loading, error, onBack }: JobDetailScreenProps) {
  const tone = detail ? jobStateTone(detail.state) : "muted";
  const failureKind = detail ? jobFailureKind(detail) : null;

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-2">
        <Button variant="ghost" size="sm" className="-ml-2 px-2" onClick={onBack}>
          <ArrowLeft aria-hidden="true" className="size-4" />
          <span>Jobs</span>
        </Button>
        {detail && (
          <div className="flex items-center gap-1.5">
            {failureKind && <span className="rounded-full bg-error-surface px-2 py-0.5 text-xs font-medium text-error-foreground">{failureKind}</span>}
            <span className={cn("inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium", stateBadgeClass(tone))}>
              <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateDotClass(tone))} />
              <span>{detail.state}</span>
            </span>
          </div>
        )}
      </div>

      <ErrorBanner error={error} hasData={detail !== null} notFoundMessage="Job not found." />

      {loading && !detail && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading job…
        </p>
      )}

      {detail && (
        <>
          <section aria-label="Job summary" className="flex flex-col gap-2 rounded-lg bg-card p-4 shadow-card">
            <h2 className="break-all font-mono text-sm font-semibold text-foreground">{detail.id || jobId}</h2>
            <dl className="grid grid-cols-[max-content_1fr] gap-x-3 gap-y-1 text-xs">
              {metadataEntries(detail).map(([label, value]) => (
                <div key={label} className="contents">
                  <dt className="text-muted-foreground">{label}</dt>
                  <dd className="min-w-0 break-all text-foreground">{value}</dd>
                </div>
              ))}
            </dl>
          </section>

          {detail.pending_question && (
            <section aria-labelledby="miniapp-question-heading" className="flex flex-col gap-1.5 rounded-lg bg-warning-surface p-4 text-warning-foreground ring-1 ring-warning/25">
              <h3 id="miniapp-question-heading" className="text-xs font-semibold uppercase tracking-wide">
                Pending question
              </h3>
              <p className="text-sm font-medium text-foreground whitespace-pre-wrap break-words">{detail.pending_question.text}</p>
            </section>
          )}

          {detail.steps && detail.steps.length > 0 && (
            <div className="rounded-lg bg-card p-3 shadow-card">
              <StepsChecklist steps={detail.steps} />
            </div>
          )}

          <section aria-labelledby="miniapp-result-heading" className="flex flex-col gap-2 rounded-lg bg-card p-4 shadow-card">
            <h3 id="miniapp-result-heading" className="text-base font-semibold tracking-tight">
              Result
            </h3>
            {detail.result.error && (
              <div role="alert" className="callout callout-error whitespace-pre-wrap break-words">
                {detail.result.error}
              </div>
            )}
            {detail.result.text ? <Markdown text={detail.result.text} /> : !detail.result.error ? <p className="text-sm text-muted-foreground">No result yet.</p> : null}
          </section>

          <section aria-labelledby="miniapp-prompt-heading" className="flex flex-col gap-2 rounded-lg bg-card p-4 shadow-card">
            <h3 id="miniapp-prompt-heading" className="text-base font-semibold tracking-tight">
              Prompt
            </h3>
            <Markdown text={detail.prompt} />
          </section>

          <section aria-labelledby="miniapp-attempts-heading" className="flex flex-col gap-2 rounded-lg bg-card p-4 shadow-card">
            <h3 id="miniapp-attempts-heading" className="text-base font-semibold tracking-tight">
              Attempts
            </h3>
            <AttemptsPanel attempts={detail.attempts} />
          </section>
        </>
      )}
    </div>
  );
}
