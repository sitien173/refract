import { Switch } from "@base-ui/react/switch";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { JobPage } from "../api";
import { pathFolderName } from "../lib/jobs";

const FIELD_LABEL = "text-[0.8125rem] font-medium text-muted-foreground";

type FilterItem = { value: string; label: string };
type RepoChoice = { value: string | null; label: string; indented?: boolean };
type JobFiltersProps = {
  filters: Record<string, string>;
  options: JobPage["options"];
  onChange: (key: string, value: string) => void;
};

function buildRepoChoices(options: JobPage["options"], filters: Record<string, string>): RepoChoice[] {
  const choices: RepoChoice[] = [{ value: null, label: "All repositories" }];
  const seenValues = new Set<string>();

  if (options.repos != null) {
    for (const repo of options.repos) {
      const repoValue = `repo:${repo.root}`;
      choices.push({ value: repoValue, label: repo.root });
      seenValues.add(repoValue);
      for (const worktree of repo.worktrees) {
        const wtValue = `project:${worktree.project_id}`;
        const baseLabel = worktree.branch.trim() || pathFolderName(worktree.root);
        const label = worktree.removed ? `${baseLabel} (Removed)` : baseLabel;
        choices.push({ value: wtValue, label, indented: true });
        seenValues.add(wtValue);
      }
    }
  } else {
    for (const project of options.projects) {
      const value = `project:${project.id}`;
      choices.push({ value, label: project.root });
      seenValues.add(value);
    }
  }

  if (filters.repo) {
    const active = `repo:${filters.repo}`;
    if (!seenValues.has(active)) choices.push({ value: active, label: filters.repo });
  } else if (filters.project) {
    const active = `project:${filters.project}`;
    if (!seenValues.has(active)) choices.push({ value: active, label: filters.project });
  }

  return choices;
}

export function JobFilters({ filters, options, onChange }: JobFiltersProps) {
  const [query, setQuery] = useState(filters.q ?? "");
  useEffect(() => setQuery(filters.q ?? ""), [filters.q]);

  // The null item stands for "no filter": it shows the "All ..." label and reports the empty value.
  const renderFilter = (key: string, label: string, items: FilterItem[]) => {
    const choices = [{ value: null, label: `All ${label.toLowerCase()}s` }, ...items];
    return (
      <div key={key} className="flex min-w-0 flex-col gap-1 max-sm:w-full">
        <span className={FIELD_LABEL}>{label}</span>
        <Select items={choices} value={filters[key] || null} onValueChange={(value) => onChange(key, value ?? "")}>
          <SelectTrigger aria-label={`Filter by ${label.toLowerCase()}`}>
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
      </div>
    );
  };

  const repoChoices = buildRepoChoices(options, filters);
  const selectedRepoValue = filters.repo ? `repo:${filters.repo}` : filters.project ? `project:${filters.project}` : null;

  const handleRepoChange = (value: string | null) => {
    if (value === null) {
      if (filters.repo) onChange("repo", "");
      if (filters.project) onChange("project", "");
      return;
    }
    if (value.startsWith("repo:")) {
      onChange("project", "");
      onChange("repo", value.slice("repo:".length));
      return;
    }
    if (value.startsWith("project:")) {
      onChange("repo", "");
      onChange("project", value.slice("project:".length));
    }
  };

  const same = (values: string[]) => values.map((value) => ({ value, label: value }));

  const renderSwitch = (key: "show_dismissed" | "show_removed", label: string) => {
    const checked = filters[key] === "1";
    const id = `job-filter-${key}`;
    return (
      <label key={key} htmlFor={id} className="inline-flex h-9 cursor-pointer items-center gap-2 text-sm text-foreground select-none">
        <Switch.Root
          id={id}
          aria-label={label}
          checked={checked}
          onCheckedChange={(next) => onChange(key, next ? "1" : "")}
          className="inline-flex h-5 w-9 shrink-0 items-center rounded-full border border-input bg-muted p-0.5 transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring data-[checked]:border-primary data-[checked]:bg-primary"
        >
          <Switch.Thumb className="size-4 rounded-full bg-card shadow-sm transition-transform data-[checked]:translate-x-4" />
        </Switch.Root>
        <span>{label}</span>
      </label>
    );
  };

  return (
    <div className="flex flex-wrap items-end gap-3">
      <label className="flex flex-col gap-1 max-sm:w-full" htmlFor="job-search">
        <span className={FIELD_LABEL}>Search</span>
        <Input
          id="job-search"
          aria-label="Search"
          placeholder="Search ID, project, state, agent, target"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") onChange("q", query);
          }}
        />
      </label>
      <Button onClick={() => onChange("q", query)}>Search</Button>
      {renderFilter("state", "State", same(options.states))}
      <div className="flex min-w-0 flex-col gap-1 max-sm:w-full">
        <span className={FIELD_LABEL}>Repository</span>
        <Select items={repoChoices} value={selectedRepoValue} onValueChange={handleRepoChange}>
          <SelectTrigger aria-label="Filter by repository">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {repoChoices.map((item) => (
              <SelectItem key={item.value === null ? "none" : item.value} value={item.value} className={item.indented ? "pl-6" : undefined}>
                {item.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      {renderFilter("agent", "Agent", same(options.agents))}
      {renderFilter("target", "Target", same(options.targets))}
      <div className="flex flex-wrap items-center gap-4">
        {renderSwitch("show_dismissed", "Show dismissed")}
        {renderSwitch("show_removed", "Show removed worktrees")}
      </div>
    </div>
  );
}
