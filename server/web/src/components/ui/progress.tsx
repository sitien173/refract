import { Progress as ProgressPrimitive } from "@base-ui/react/progress";
import { cn } from "@/lib/utils";

type ProgressProps = ProgressPrimitive.Root.Props & { indicatorClassName?: string };

/** A thin bar; it is indeterminate when `value` is null. */
export function Progress({ className, indicatorClassName, ...props }: ProgressProps) {
  return (
    <ProgressPrimitive.Root data-slot="progress" className={cn("w-full", className)} {...props}>
      <ProgressPrimitive.Track data-slot="progress-track" className="relative block h-1.5 w-full overflow-hidden rounded-full bg-muted">
        <ProgressPrimitive.Indicator data-slot="progress-indicator" className={cn("block h-full rounded-full bg-primary", indicatorClassName)} />
      </ProgressPrimitive.Track>
    </ProgressPrimitive.Root>
  );
}
