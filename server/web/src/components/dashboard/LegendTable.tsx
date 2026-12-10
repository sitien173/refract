import { cn } from "@/lib/utils";
import { fixed } from "../../lib/format";
import type { ChartSeriesMeta } from "../../lib/series";

export type LegendTableProps = {
  ariaLabel: string;
  series: readonly ChartSeriesMeta[];
  formatValue?: (value: number) => string;
  className?: string;
};

function defaultFormatValue(value: number): string {
  return Number.isInteger(value) ? value.toLocaleString() : fixed(value, 2);
}

export function LegendTable({ ariaLabel, series, formatValue = defaultFormatValue, className }: LegendTableProps) {
  return (
    <div className={cn("overflow-x-auto border-t border-border/70 pt-2", className)}>
      <table aria-label={ariaLabel} className="w-full border-collapse text-left text-xs">
        <thead className="text-muted-foreground">
          <tr>
            <th scope="col" className="py-1 pr-3 font-medium">
              Series
            </th>
            <th scope="col" className="py-1 px-2 text-right font-medium">
              Min
            </th>
            <th scope="col" className="py-1 px-2 text-right font-medium">
              Max
            </th>
            <th scope="col" className="py-1 px-2 text-right font-medium">
              Mean
            </th>
            <th scope="col" className="py-1 px-2 text-right font-medium">
              Median
            </th>
            <th scope="col" className="py-1 pl-2 text-right font-medium">
              Count
            </th>
          </tr>
        </thead>
        <tbody>
          {series.map((item) => {
            const empty = item.stats.count === 0;
            const minText = empty || item.stats.min === null ? "-" : formatValue(item.stats.min);
            const maxText = empty || item.stats.max === null ? "-" : formatValue(item.stats.max);
            const meanText = empty || item.stats.mean === null ? "-" : formatValue(item.stats.mean);
            const medianText = empty || item.stats.median === null ? "-" : formatValue(item.stats.median);
            const countText = empty ? "-" : item.stats.count.toLocaleString();

            return (
              <tr key={item.key} className="border-t border-border/50">
                <td className="py-1 pr-3">
                  <span className="inline-flex min-w-0 items-center gap-1.5">
                    <span aria-hidden="true" className="size-2 shrink-0 rounded-[2px]" style={{ backgroundColor: item.color }} />
                    <span title={item.tooltip ?? item.label} className="max-sm:max-w-36 truncate font-medium text-foreground">
                      {item.label}
                    </span>
                  </span>
                </td>
                <td className="py-1 px-2 text-right tabular-nums text-foreground">{minText}</td>
                <td className="py-1 px-2 text-right tabular-nums text-foreground">{maxText}</td>
                <td className="py-1 px-2 text-right tabular-nums text-foreground">{meanText}</td>
                <td className="py-1 px-2 text-right tabular-nums text-foreground">{medianText}</td>
                <td className="py-1 pl-2 text-right tabular-nums text-muted-foreground">{countText}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
