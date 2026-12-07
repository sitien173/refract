import { Circle, CircleCheck, CircleSlash, CircleX, LoaderCircle, type LucideIcon } from "lucide-react";
import { useId } from "react";
import type { Step, StepStatus } from "../api";

export type StepsChecklistProps = {
  steps: readonly Step[] | null | undefined;
};

type StatusConfig = {
  icon: LucideIcon;
  label: string;
  iconClass: string;
  titleClass: string;
};

const STATUS_CONFIG: Record<StepStatus, StatusConfig> = {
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

export function StepsChecklist({ steps }: StepsChecklistProps) {
  const headingId = useId();
  if (!steps || steps.length === 0) return null;

  return (
    <section aria-labelledby={headingId} className="flex min-w-0 flex-col gap-2 rounded-md bg-muted/50 p-3 text-sm [overflow-anchor:none]">
      <h3 id={headingId} className="text-xs font-medium text-muted-foreground">
        Steps
      </h3>
      <ol aria-labelledby={headingId} className="flex flex-col gap-1.5">
        {keyedSteps(steps).map(({ key, step }) => {
          const { icon: Icon, label, iconClass, titleClass } = STATUS_CONFIG[step.status];
          return (
            <li key={key} data-status={step.status} className="flex items-start gap-2">
              <Icon aria-hidden="true" className={iconClass} />
              <span className="sr-only">{label}: </span>
              <span className={titleClass}>{step.title}</span>
            </li>
          );
        })}
      </ol>
    </section>
  );
}
