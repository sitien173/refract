import { ChevronRight, Circle, CircleCheck, CircleSlash, CircleX, LoaderCircle, type LucideIcon } from "lucide-react";
import type { ReactNode } from "react";
import type { Step, StepStatus } from "../api";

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
};

export function StepList({ steps, className, renderChildren }: StepListProps) {
  return (
    <ol className={className ? `flex flex-col gap-1.5 ${className}` : "flex flex-col gap-1.5"}>
      {keyedSteps(steps).map(({ key, step }, index) => {
        const { icon: Icon, label, iconClass, titleClass } = STEP_STATUS_CONFIG[step.status];
        const children = renderChildren?.(step, index);
        const row = (
          <>
            <Icon aria-hidden="true" className={iconClass} />
            <span className="sr-only">{label}: </span>
            <span className={titleClass}>{step.title}</span>
          </>
        );
        if (!children) {
          return (
            <li key={key} data-status={step.status} className="flex items-start gap-2">
              {row}
            </li>
          );
        }
        return (
          <li key={key} data-status={step.status} className="min-w-0">
            <div className="flex items-start gap-2">{row}</div>
            <div className="min-w-0 pl-6">{children}</div>
          </li>
        );
      })}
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
