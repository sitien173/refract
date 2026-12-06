import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { JobPage } from "../api";

type FilterItem = { value: string; label: string };
type JobFiltersProps = {
  filters: Record<string, string>;
  options: JobPage["options"];
  onChange: (key: string, value: string) => void;
};

export function JobFilters({ filters, options, onChange }: JobFiltersProps) {
  const [query, setQuery] = useState(filters.q ?? "");
  useEffect(() => setQuery(filters.q ?? ""), [filters.q]);

  // The null item stands for "no filter": it shows the "All ..." label and reports the empty value.
  const renderFilter = (key: string, label: string, items: FilterItem[]) => {
    const choices = [{ value: null, label: `All ${label.toLowerCase()}s` }, ...items];
    return (
      <Select key={key} items={choices} value={filters[key] || null} onValueChange={(value) => onChange(key, value ?? "")}>
        <SelectTrigger aria-label={`Filter by ${label.toLowerCase()}`} className="h-8 min-w-36 px-2.5 text-[0.8125rem]">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {choices.map((item) => (
            <SelectItem key={item.value === null ? "none" : `value:${item.value}`} value={item.value}>
              {item.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    );
  };

  const same = (values: string[]) => values.map((value) => ({ value, label: value }));

  return (
    <div className="flex flex-wrap items-center gap-2 border-b border-divider bg-card px-3 py-1.5">
      <label className="sr-only" htmlFor="job-search">
        Search jobs
      </label>
      <Input
        id="job-search"
        aria-label="Search jobs"
        placeholder="Search jobs…"
        className="h-8 w-48 px-2.5 text-[0.8125rem]"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") onChange("q", query);
        }}
      />
      <Button size="sm" onClick={() => onChange("q", query)}>
        Search
      </Button>
      {renderFilter("state", "State", same(options.states))}
      {renderFilter(
        "project",
        "Project",
        options.projects.map((p) => ({ value: p.id, label: p.root })),
      )}
      {renderFilter("agent", "Agent", same(options.agents))}
      {renderFilter("target", "Target", same(options.targets))}
    </div>
  );
}
