import { type ReactNode, useId } from "react";
import type { CoordinatorProgress, Step } from "../api";
import { pathFolderName } from "../lib/jobs";
import { StepList } from "./StepsChecklist";

function currentStep(steps: readonly Step[]): Step | null {
  for (const status of ["in_progress", "failed", "pending"] as const) {
    const match = steps.find((step) => step.status === status);
    if (match) return match;
  }
  return null;
}

export type CoordinatorProgressCardProps = {
  snapshot: CoordinatorProgress;
  /** Content shown under a step, such as the jobs that run it. */
  renderStepChildren?: (step: Step, index: number) => ReactNode;
};

export function CoordinatorProgressCard({ snapshot, renderStepChildren }: CoordinatorProgressCardProps) {
  const headingId = useId();
  const doneCount = snapshot.steps.filter((step) => step.status === "done").length;
  const current = currentStep(snapshot.steps);
  const folderName = snapshot.repo_root ? pathFolderName(snapshot.repo_root) : "";

  return (
    <article aria-labelledby={headingId} className="flex flex-col gap-3 rounded-lg bg-card p-4 shadow-card">
      <div className="flex flex-col gap-1">
        <div className="flex items-start justify-between gap-2">
          <h3 id={headingId} className="min-w-0 truncate text-base font-semibold tracking-tight">
            {snapshot.title}
          </h3>
          <span className="shrink-0 text-xs font-medium text-muted-foreground tabular-nums">
            {doneCount}/{snapshot.steps.length}
          </span>
        </div>
        {snapshot.repo_root && (
          <span title={snapshot.repo_root} className="min-w-0 truncate text-xs text-muted-foreground">
            {folderName}
          </span>
        )}
        {current && (
          <p className="truncate text-xs text-muted-foreground">
            Current: <span className="font-medium text-foreground">{current.title}</span>
          </p>
        )}
      </div>

      <section aria-label={`${snapshot.title} steps`} className="min-w-0 rounded-md bg-muted/50 p-3 text-sm [overflow-anchor:none]">
        <StepList steps={snapshot.steps} renderChildren={renderStepChildren} />
      </section>
    </article>
  );
}
