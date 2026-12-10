import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { STATS_DAYS, type StatsDays } from "../../api";

export function formatDaysLabel(days: StatsDays): string {
  return days === 1 ? "1 day" : `${days} days`;
}

export type TimeRangePickerProps = {
  value: StatsDays;
  onChange: (days: StatsDays) => void;
  disabled?: boolean;
  className?: string;
};

export function TimeRangePicker({ value, onChange, disabled = false, className }: TimeRangePickerProps) {
  return (
    <fieldset className={cn("inline-flex items-center gap-1 rounded-md border border-border bg-card p-0.5 shadow-card", className)}>
      <legend className="sr-only">Time range</legend>
      {STATS_DAYS.map((option) => (
        <Button
          key={option}
          size="sm"
          variant={option === value ? "default" : "ghost"}
          aria-pressed={option === value}
          disabled={disabled}
          className="h-7 px-2.5 text-xs max-sm:min-h-10"
          onClick={() => onChange(option)}
        >
          {formatDaysLabel(option)}
        </Button>
      ))}
    </fieldset>
  );
}
