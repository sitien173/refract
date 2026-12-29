import { useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { MemoryEntry, MemoryScope } from "../api";
import { Alert, Chevron, SECTION } from "./board/common";

export type MemoryViewProps = {
  scopes: MemoryScope[] | null;
  loading?: boolean;
  error?: string | null;
};

const KINDS = ["preference", "decision", "constraint", "style"].map((kind) => ({ value: kind, label: kind }));

const scopeId = (scope: MemoryScope) => `${scope.tier}:${scope.key}`;
const scopeName = (scope: MemoryScope) => (scope.tier === "global" ? "Global" : scope.root || scope.key);

type Choice = { value: string | null; label: string };

function Filter({ label, items, value, onChange }: { label: string; items: Choice[]; value: string | null; onChange: (value: string | null) => void }) {
  return (
    <div className="min-w-0 max-sm:w-full">
      <Select items={items} value={value} onValueChange={onChange}>
        <SelectTrigger aria-label={label}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {items.map((item) => (
            <SelectItem key={item.value ?? "all"} value={item.value}>
              {item.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

function EntryRows({ entries, label }: { entries: MemoryEntry[]; label: string }) {
  return (
    <ul aria-label={label} className="flex flex-col divide-y divide-border">
      {entries.map((entry) => (
        <li key={`${entry.id} ${entry.date} ${entry.title}`} className="flex min-w-0 flex-col gap-1 py-3">
          <div className="flex flex-wrap items-center gap-2">
            <p className="min-w-0 text-sm font-medium break-words">{entry.title}</p>
            {entry.pinned && <Badge tone="running">Pinned</Badge>}
            {entry.confidence === "inferred" && <Badge tone="neutral">Not shown to sessions</Badge>}
          </div>
          <p className="text-xs text-muted-foreground">{[entry.kind, entry.confidence, entry.date, entry.id].filter(Boolean).join(" · ")}</p>
          {entry.reason && <p className="max-w-prose text-sm break-words whitespace-pre-wrap">{entry.reason}</p>}
        </li>
      ))}
    </ul>
  );
}

/** The remembered preferences and decisions: the global entries first, then one section for each repository. It changes nothing. */
export function MemoryView({ scopes, loading, error }: MemoryViewProps) {
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState<string | null>(null);
  const [scopeFilter, setScopeFilter] = useState<string | null>(null);

  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (entry: MemoryEntry) => {
    if (kind && entry.kind !== kind) return false;
    const text = `${entry.id} ${entry.title} ${entry.reason}`.toLowerCase();
    return words.every((word) => text.includes(word));
  };
  // A scope can leave the store while its filter is set, so the filter counts only while the scope exists.
  const activeScope = scopes?.some((scope) => scopeId(scope) === scopeFilter) ? scopeFilter : null;
  const shown = (scopes ?? [])
    .filter((scope) => !activeScope || scopeId(scope) === activeScope)
    .map((scope) => ({ scope, active: scope.active.filter(matches), superseded: scope.superseded.filter(matches) }))
    .filter(({ scope, active, superseded }) => active.length + superseded.length + scope.unreadable.length > 0 || scope.error);
  const found = shown.some(({ active, superseded }) => active.length + superseded.length > 0);
  const total = (scopes ?? []).reduce((sum, scope) => sum + scope.active.length + scope.superseded.length, 0);

  return (
    <main className="mx-auto flex w-full max-w-[1200px] flex-col gap-4 px-4 py-4 sm:px-6">
      <header className="flex flex-col gap-1">
        <h1 className="text-2xl font-semibold tracking-tight">Memory</h1>
        <p className="text-sm text-muted-foreground">Preferences and decisions that new sessions read. This page changes nothing.</p>
      </header>
      <Alert message={error} />
      {loading && !scopes ? <p className="text-sm text-muted-foreground">Loading memory</p> : null}
      {total > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          <div className="max-sm:w-full sm:w-64">
            <Input aria-label="Search memory" placeholder="Search ID, title, reason" value={query} onChange={(e) => setQuery(e.target.value)} />
          </div>
          <Filter label="Filter by kind" items={[{ value: null, label: "All kinds" }, ...KINDS]} value={kind} onChange={setKind} />
          <Filter
            label="Filter by scope"
            items={[{ value: null, label: "All scopes" }, ...(scopes ?? []).map((scope) => ({ value: scopeId(scope), label: scopeName(scope) }))]}
            value={activeScope}
            onChange={setScopeFilter}
          />
        </div>
      )}
      {scopes && total === 0 && !error ? (
        <p className="text-sm text-muted-foreground">No memory yet. In a Claude Code session, ask to remember a preference, or use /refract:remember.</p>
      ) : null}
      {total > 0 && !found ? (
        <p role="status" className="text-sm text-muted-foreground">
          No entry matches the filters.
        </p>
      ) : null}
      {shown.map(({ scope, active, superseded }) => {
        const id = scopeId(scope);
        const name = scopeName(scope);
        return (
          <section key={id} aria-labelledby={`memory-${id}`} className={SECTION}>
            <div className="flex flex-wrap items-baseline justify-between gap-x-4">
              <h2 id={`memory-${id}`} className={scope.tier === "global" ? "text-base font-semibold" : "font-mono text-sm break-all"}>
                {name}
              </h2>
              <span className="text-xs text-muted-foreground tabular-nums">{active.length} active</span>
            </div>
            <Alert message={scope.error} />
            {scope.unreadable.length > 0 && (
              <div className="callout callout-warning">
                <p>The server cannot read these sections. Correct them in the memory file:</p>
                <ul className="list-disc pl-5">
                  {[...new Set(scope.unreadable)].map((heading) => (
                    <li key={heading} className="break-words">
                      {heading}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {active.length > 0 && <EntryRows entries={active} label={`Active entries of ${name}`} />}
            {superseded.length > 0 && (
              <Collapsible>
                <CollapsibleTrigger className="group min-h-10 text-sm font-medium">
                  <Chevron />
                  Superseded ({superseded.length})
                </CollapsibleTrigger>
                <CollapsibleContent>
                  <EntryRows entries={superseded} label={`Superseded entries of ${name}`} />
                </CollapsibleContent>
              </Collapsible>
            )}
          </section>
        );
      })}
    </main>
  );
}
