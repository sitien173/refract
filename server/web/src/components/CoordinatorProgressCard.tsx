import { ChevronRight, X } from "lucide-react";
import { type ReactNode, useId, useState } from "react";
import { Button } from "@/components/ui/button";
import type { CoordinatorProgress, Step } from "../api";
import { pathFolderName } from "../lib/jobs";
import { elapsedMs, formatDurationCompact } from "../lib/overview";
import { StepList } from "./StepsChecklist";

function currentStep(steps: readonly Step[]): Step | null {
  for (const status of ["in_progress", "failed", "pending"] as const) {
    const match = steps.find((step) => step.status === status);
    if (match) return match;
  }
  return null;
}

/** Elapsed time of the current run: frozen at `finished_at`, else live. Null when a timestamp is invalid. */
function runElapsedMs(snapshot: CoordinatorProgress, nowMs: number, offsetMs: number): number | null {
  const ms = snapshot.finished_at ? Date.parse(snapshot.finished_at) - Date.parse(snapshot.first_seen_at) : elapsedMs(snapshot.first_seen_at, nowMs, offsetMs);
  return ms !== null && Number.isFinite(ms) ? ms : null;
}

export type CoordinatorProgressCardProps = {
  snapshot: CoordinatorProgress;
  /** Client time in milliseconds. */
  nowMs: number;
  /** Server clock minus client clock in milliseconds. */
  offsetMs: number;
  /** Content shown under a step, such as the jobs that run it. */
  renderStepChildren?: (step: Step, index: number) => ReactNode;
  /** Removes the card, for example when its Coordinator session stopped mid-run. */
  onClose?: () => void;
  /** Content shown below the steps, such as jobs that belong to no single step. */
  footer?: ReactNode;
};

export function CoordinatorProgressCard({ snapshot, nowMs, offsetMs, renderStepChildren, onClose, footer }: CoordinatorProgressCardProps) {
  const headingId = useId();
  const doneCount = snapshot.steps.filter((step) => step.status === "done").length;
  const current = currentStep(snapshot.steps);
  const folderName = snapshot.repo_root ? pathFolderName(snapshot.repo_root) : "";
  const trimmedRoot = snapshot.repo_root.replace(/[/\\]+$/, "");
  const parentPath = trimmedRoot.endsWith(folderName) ? trimmedRoot.slice(0, trimmedRoot.length - folderName.length) : "";
  const elapsed = runElapsedMs(snapshot, nowMs, offsetMs);
  const [stepsOpen, setStepsOpen] = useState(true);

  return (
    <article aria-labelledby={headingId} className="flex flex-col gap-3 rounded-lg bg-card p-4 shadow-card">
      <div className="flex flex-col gap-1">
        <div className="flex items-start justify-between gap-2">
          <h3 id={headingId} className="min-w-0 truncate text-base font-semibold tracking-tight">
            {snapshot.title}
          </h3>
          <div className="flex shrink-0 items-center gap-1">
            <span className="text-xs font-medium text-muted-foreground tabular-nums">
              {doneCount}/{snapshot.steps.length}
            </span>
            {onClose && (
              <Button variant="ghost" size="icon" className="-my-1 size-6 text-muted-foreground" aria-label={`Close ${snapshot.title}`} onClick={onClose}>
                <X aria-hidden="true" className="size-3.5" />
              </Button>
            )}
          </div>
        </div>
        {(snapshot.repo_root || snapshot.branch || elapsed !== null) && (
          <div className="flex min-w-0 items-center gap-x-2 text-xs text-muted-foreground">
            {snapshot.repo_root && (
              <span title={snapshot.repo_root} className="flex min-w-0 items-baseline">
                <span className="min-w-0 shrink-[1000] truncate">{parentPath}</span>
                <span className="min-w-0 truncate">{folderName}</span>
              </span>
            )}
            {snapshot.branch && (
              <span data-testid="coordinator-branch" className="max-w-[40%] shrink-0 truncate font-medium text-foreground">
                {snapshot.branch}
              </span>
            )}
            {elapsed !== null && (
              <span data-testid="coordinator-elapsed" className="shrink-0 tabular-nums">
                {formatDurationCompact(elapsed)}
              </span>
            )}
          </div>
        )}
        {current && (
          <p className="truncate text-xs text-muted-foreground">
            Current: <span className="font-medium text-foreground">{current.title}</span>
          </p>
        )}
      </div>

      <section aria-label={`${snapshot.title} steps`} className="min-w-0 rounded-md bg-muted/50 text-sm [overflow-anchor:none]">
        <details className="group/steps" open={stepsOpen} onToggle={(e) => setStepsOpen(e.currentTarget.open)}>
          <summary className="flex cursor-pointer select-none items-center gap-1.5 list-none px-3 py-2 text-xs font-medium text-muted-foreground [&::-webkit-details-marker]:hidden">
            <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 transition-transform group-open/steps:rotate-90" />
            <span>Steps</span>
          </summary>
          <StepList steps={snapshot.steps} renderChildren={renderStepChildren} className="px-3 pb-3" />
        </details>
      </section>
      {footer}
    </article>
  );
}
