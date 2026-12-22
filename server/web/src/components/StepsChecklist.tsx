import { ChevronRight, Circle, CircleCheck, CircleSlash, CircleX, LoaderCircle, type LucideIcon } from "lucide-react";
import { type ReactNode, useState } from "react";
import type { Step, StepStatus } from "../api";
import { completedPrefixLength, completedRangeLabel } from "../lib/overview";

export type StepsChecklistProps = {
  steps: readonly Step[] | null | undefined;
  onToggle?: () => void;
};

export type StepStatusConfig = {
  icon: LucideIcon;
  label: string;
  iconClass: string;
  titleClass: string;
};

export const STEP_STATUS_CONFIG: Record<StepStatus, StepStatusConfig> = {
  pending: {
    icon: Circle,
    label: "Pending",
    iconClass: "size-4 shrink-0 mt-0.5 text-muted-foreground",
    titleClass: "min-w-0 break-words leading-5 text-muted-foreground",
  },
  in_progress: {
    icon: LoaderCircle,
    label: "In progress",
    iconClass: "size-4 shrink-0 mt-0.5 text-primary motion-safe:animate-spin",
    titleClass: "min-w-0 break-words leading-5 text-foreground",
  },
  done: {
    icon: CircleCheck,
    label: "Done",
    iconClass: "size-4 shrink-0 mt-0.5 text-foreground",
    titleClass: "min-w-0 break-words leading-5 text-foreground",
  },
  skipped: {
    icon: CircleSlash,
    label: "Skipped",
    iconClass: "size-4 shrink-0 mt-0.5 text-muted-foreground",
    titleClass: "min-w-0 break-words leading-5 text-muted-foreground line-through",
  },
  failed: {
    icon: CircleX,
    label: "Failed",
    iconClass: "size-4 shrink-0 mt-0.5 text-destructive",
    titleClass: "min-w-0 break-words leading-5 text-error-foreground",
  },
};

function keyedSteps(steps: readonly Step[]): { key: string; step: Step }[] {
  const counts = new Map<string, number>();
  return steps.map((step) => {
    const seen = (counts.get(step.title) ?? 0) + 1;
    counts.set(step.title, seen);
    return { key: `${step.title}-${seen}`, step };
  });
}

export type StepListProps = {
  steps: readonly Step[];
  className?: string;
  /** Content shown under a step, such as the jobs that run it. `index` is the position in `steps`. */
  renderChildren?: (step: Step, index: number) => ReactNode;
  /**
   * Folds the leading done or skipped steps into one row, such as "Steps 1 to 6 done", that starts collapsed. A step with children
   * stays visible, and so does every step after it.
   */
  collapseCompleted?: boolean;
};

export function StepList({ steps, className, renderChildren, collapseCompleted = false }: StepListProps) {
  const [completedOpen, setCompletedOpen] = useState(false);
  const listClass = className ? `flex flex-col gap-1.5 ${className}` : "flex flex-col gap-1.5";
  const children = steps.map((step, index) => renderChildren?.(step, index));
  const items = keyedSteps(steps).map(({ key, step }, index) => {
    const { icon: Icon, label, iconClass, titleClass } = STEP_STATUS_CONFIG[step.status];
    const stepChildren = children[index];
    const row = (
      <>
        <Icon aria-hidden="true" className={iconClass} />
        <span className="sr-only">{label}: </span>
        <span className={titleClass}>{step.title}</span>
      </>
    );
    if (!stepChildren) {
      return (
        <li key={key} data-status={step.status} className="flex items-start gap-2">
          {row}
        </li>
      );
    }
    return (
      <li key={key} data-status={step.status} className="min-w-0">
        <div className="flex items-start gap-2">{row}</div>
        <div className="min-w-0 pl-6">{stepChildren}</div>
      </li>
    );
  });
  const collapsed = collapseCompleted ? completedPrefixLength(steps, (index) => Boolean(children[index])) : 0;
  if (collapsed === 0) return <ol className={listClass}>{items}</ol>;
  return (
    <ol className={listClass}>
      <li data-completed-steps={collapsed} className="min-w-0">
        <details className="group/done" open={completedOpen} onToggle={(e) => setCompletedOpen(e.currentTarget.open)}>
          <summary className="flex cursor-pointer select-none items-start gap-2 list-none rounded-sm text-foreground [&::-webkit-details-marker]:hidden">
            <CircleCheck aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-foreground" />
            <span className="min-w-0 leading-5 font-medium">{completedRangeLabel(steps, collapsed)}</span>
            <ChevronRight aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-muted-foreground transition-transform group-open/done:rotate-90" />
          </summary>
          <ol className="mt-1.5 flex flex-col gap-1.5 pl-6">{items.slice(0, collapsed)}</ol>
        </details>
      </li>
      {items.slice(collapsed)}
    </ol>
  );
}

export function StepsChecklist({ steps, onToggle }: StepsChecklistProps) {
  if (!steps || steps.length === 0) return null;
  const doneCount = steps.filter((step) => step.status === "done").length;

  return (
    <section aria-label="Steps" className="min-w-0 rounded-md bg-muted/50 text-sm [overflow-anchor:none]">
      <details className="group/steps" onToggle={onToggle}>
        <summary className="flex cursor-pointer select-none items-center gap-1.5 list-none px-3 py-2 text-xs font-medium text-muted-foreground [&::-webkit-details-marker]:hidden">
          <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 transition-transform group-open/steps:rotate-90" />
          <span>
            Steps {doneCount}/{steps.length}
          </span>
        </summary>
        <StepList steps={steps} className="px-3 pb-3" />
      </details>
    </section>
  );
}
