import { ChevronRight } from "lucide-react";
import { useId, useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { isTerminalJobState, type JobDetail } from "../../api";
import { clip } from "../../transcript/brief";
import type { TranscriptRow } from "../../transcript/reduce";
import { summarizeTranscript, type TestStatus } from "../../transcript/summary";

export type JobOutcomeSummaryProps = {
  detail: Pick<JobDetail, "state" | "failure_kind" | "result">;
  rows: readonly TranscriptRow[];
  /** True while more transcript pages remain to load, so the derived lists may be incomplete. */
  hasMore: boolean;
  onOpenTab?: (tab: "result" | "metadata") => void;
};

const NONE = "None found in the transcript";
/** Counts in the always-visible strip stay short; the details say where they come from. */
const NONE_SHORT = "None found";

const STATE_LABELS: Record<string, string> = {
  queued: "Queued",
  running: "Running",
  succeeded: "Succeeded",
  failed: "Failed",
  cancelled: "Cancelled",
  interrupted: "Interrupted",
};

const TEST_STATUS_LABELS: Record<TestStatus, string> = {
  passed: "Passed",
  failed: "Failed",
  error: "Tool reported an error",
  running: "Running",
  interrupted: "Interrupted",
  unknown: "Result not shown",
};

const TEST_STATUS_CLASS: Record<TestStatus, string> = {
  passed: "bg-success/12 text-success",
  failed: "bg-error-surface text-destructive",
  error: "bg-error-surface text-destructive",
  running: "bg-primary/12 text-primary",
  interrupted: "bg-warning-surface text-warning",
  unknown: "bg-muted text-foreground",
};

const firstLine = (text: string) =>
  text
    .split("\n")
    .find((line) => line.trim())
    ?.trim() ?? "";

function outcomeText(state: string, failureKind: string | null | undefined): string {
  const label = STATE_LABELS[state] ?? state;
  if (failureKind) return `${label} (${failureKind})`;
  if (state === "failed") return `${label} (failure kind not reported)`;
  return label;
}

function countLabel(count: number, one: string, many: string): string {
  return count === 0 ? NONE_SHORT : `${count} ${count === 1 ? one : many}`;
}

/** Outcome, tests, changed files, and warnings at a glance, with the derived lists behind a disclosure. */
export function JobOutcomeSummary({ detail, rows, hasMore, onOpenTab }: JobOutcomeSummaryProps) {
  const [open, setOpen] = useState(false);
  const headingId = useId();
  const summary = useMemo(() => summarizeTranscript(rows), [rows]);
  const terminal = isTerminalJobState(detail.state);
  const failureKind = detail.failure_kind ?? detail.result?.failure_kind ?? null;
  const error = detail.result?.error?.trim() ?? "";
  const errorHead = error ? clip(firstLine(error)) : "";
  const resultText = detail.result?.text?.trim() ?? "";
  const unhappy = detail.state === "failed" || detail.state === "cancelled" || detail.state === "interrupted";

  const testStatuses = new Map<TestStatus, number>();
  for (const test of summary.tests) testStatuses.set(test.status, (testStatuses.get(test.status) ?? 0) + 1);
  const testDetail = [...testStatuses].map(([status, count]) => `${count} ${TEST_STATUS_LABELS[status].toLowerCase()}`).join(", ");

  return (
    <section aria-labelledby={headingId} className="text-sm">
      <Collapsible open={open} onOpenChange={setOpen} className="flex flex-col gap-1.5">
        {/* One line in the fixed header, so the transcript below keeps its room. */}
        <div className="flex flex-wrap items-baseline gap-x-4 gap-y-1">
          <h3 id={headingId} className="sr-only">
            Summary
          </h3>
          <dl className="flex min-w-0 flex-1 flex-wrap gap-x-4 gap-y-1">
            <div className="flex items-baseline gap-1.5">
              <dt className="font-medium">Outcome</dt>
              <dd>{outcomeText(detail.state, failureKind)}</dd>
            </div>
            <div className="flex items-baseline gap-1.5">
              <dt className="font-medium">Tests</dt>
              <dd>
                {countLabel(summary.tests.length, "test run", "test runs")}
                {testDetail && <span>: {testDetail}</span>}
              </dd>
            </div>
            <div className="flex items-baseline gap-1.5">
              <dt className="font-medium">Changed files</dt>
              <dd>{countLabel(summary.changedFiles.length, "file", "files")}</dd>
            </div>
            <div className="flex items-baseline gap-1.5">
              <dt className="font-medium">Warnings</dt>
              <dd>{countLabel(summary.warnings.length, "warning", "warnings")}</dd>
            </div>
          </dl>
          <CollapsibleTrigger className="ml-auto w-auto rounded-sm font-medium text-primary underline-offset-4 hover:underline">
            <ChevronRight aria-hidden="true" className="transcript-chevron size-4 shrink-0" />
            {open ? "Hide details" : "Show details"}
          </CollapsibleTrigger>
        </div>
        {unhappy && (
          <p className={detail.state === "failed" ? "break-words text-destructive" : "break-words text-warning-foreground"}>
            {errorHead ? (
              <>
                <span className="font-medium">Error: </span>
                {errorHead}
              </>
            ) : (
              "No error text reported."
            )}
          </p>
        )}
        <CollapsibleContent className="flex max-h-72 flex-col gap-2 overflow-y-auto pt-1">
          <p className="text-muted-foreground">
            Tests, changed files, and warnings are derived from the transcript
            {hasMore ? ", and more events have not loaded yet." : terminal ? "." : " so far; the job has not finished."}
          </p>
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="font-medium">Result:</span>
            <span className="min-w-0 break-words">{resultText ? clip(firstLine(resultText)) : terminal ? "No result text." : "No result yet."}</span>
            {onOpenTab && resultText && (
              <Button variant="ghost" size="sm" className="h-auto px-1 py-0.5 text-sm text-primary underline underline-offset-4" onClick={() => onOpenTab("result")}>
                Open the Result tab
              </Button>
            )}
            {onOpenTab && error && error !== errorHead && (
              <Button variant="ghost" size="sm" className="h-auto px-1 py-0.5 text-sm text-primary underline underline-offset-4" onClick={() => onOpenTab("metadata")}>
                Full error in Metadata
              </Button>
            )}
          </div>
          <div className="grid gap-3 xl:grid-cols-3">
            <section aria-label="Tests" className="flex min-w-0 flex-col gap-1">
              <h4 className="font-semibold">Tests</h4>
              {summary.tests.length === 0 ? (
                <p>{NONE}</p>
              ) : (
                <ul className="flex flex-col gap-2">
                  {summary.tests.map((test) => (
                    <li key={test.rowId} className="flex flex-col gap-0.5">
                      <span className="flex flex-wrap items-center gap-2">
                        <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${TEST_STATUS_CLASS[test.status]}`}>{TEST_STATUS_LABELS[test.status]}</span>
                        <code className="min-w-0 font-mono text-xs break-all">{clip(test.command)}</code>
                      </span>
                      {test.evidence && <span className="font-mono text-xs break-all text-muted-foreground">{test.evidence}</span>}
                    </li>
                  ))}
                </ul>
              )}
            </section>
            <section aria-label="Changed files" className="flex min-w-0 flex-col gap-1">
              <h4 className="font-semibold">Changed files</h4>
              {summary.changedFiles.length === 0 ? (
                <p>{NONE}</p>
              ) : (
                <ul className="flex flex-col gap-1">
                  {summary.changedFiles.map((changed) => (
                    <li key={changed.path} className="flex flex-col">
                      <code className="font-mono text-xs break-all">{changed.path}</code>
                      <span className="text-xs text-muted-foreground">
                        {changed.change ?? "change type not reported"} · {changed.sources.map((source) => (source === "reported" ? "reported by the CLI" : source)).join(", ")}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </section>
            <section aria-label="Warnings" className="flex min-w-0 flex-col gap-1">
              <h4 className="font-semibold">Warnings</h4>
              {summary.warnings.length === 0 ? (
                <p>{NONE}</p>
              ) : (
                <ul className="flex flex-col gap-1">
                  {summary.warnings.map((warning) => (
                    <li key={warning.rowId} className="flex flex-col">
                      <span className="break-words">{warning.title}</span>
                      {warning.detail && <span className="text-xs break-all text-muted-foreground">{warning.detail}</span>}
                    </li>
                  ))}
                </ul>
              )}
            </section>
          </div>
        </CollapsibleContent>
      </Collapsible>
    </section>
  );
}
