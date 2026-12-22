import { type ReactNode, useState } from "react";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import type { BoardPhase } from "../../api";
import { type Board, type ChecklistStep, checklistOf, currentPhaseOf, defaultOpenPhases, isDonePhase, NOT_SET, phaseProgress, phaseStatusInfo } from "../../lib/board";
import { Chevron, HEADING, RelativeTime, StatusBadge } from "./common";

export type PhaseTimelineProps = {
  board: Board;
  now: number;
  selected: number | null;
  onSelect: (phase: number) => void;
};

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </>
  );
}

const mono = (value: string | null) => (value ? <span className="font-mono text-sm break-all">{value}</span> : NOT_SET);

function Checklist({ steps }: { steps: ChecklistStep[] }) {
  const done = steps.filter((step) => step.status === "done").length;
  return (
    <div className="flex flex-col gap-1">
      <p className="text-sm font-medium">
        Steps: {done} of {steps.length} done
      </p>
      <ol aria-label="Phase steps" className="flex flex-col gap-1 text-sm">
        {steps.map((step, index) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: steps have no ID and can repeat a name.
          <li key={index} className="flex flex-wrap items-center gap-2">
            <StatusBadge tone={step.status === "done" ? "success" : step.status === "blocked" ? "destructive" : step.status === "doing" ? "primary" : "muted"}>
              {step.status}
            </StatusBadge>
            <span className="min-w-0 break-words">{step.step}</span>
          </li>
        ))}
      </ol>
    </div>
  );
}

type PhaseItemProps = {
  phase: BoardPhase;
  claims: string[];
  current: boolean;
  steps: ChecklistStep[];
  open: boolean;
  onOpenChange: (open: boolean) => void;
  selected: boolean;
  onSelect: () => void;
  now: number;
};

function PhaseItem({ phase, claims, current, steps, open, onOpenChange, selected, onSelect, now }: PhaseItemProps) {
  const status = phaseStatusInfo(phase.status);
  return (
    <li className={`rounded-md border p-3 ${current ? "border-primary" : "border-border"}`}>
      <Collapsible open={open} onOpenChange={onOpenChange} className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <CollapsibleTrigger className="min-h-10 w-auto min-w-0 flex-1 rounded-md text-base font-semibold" aria-label={`Phase ${phase.number}: ${phase.title}`}>
            <Chevron />
            <span className="shrink-0 tabular-nums">Phase {phase.number}</span>
            <span className="min-w-0 break-words font-medium">{phase.title}</span>
          </CollapsibleTrigger>
          <span className="flex flex-wrap items-center gap-2">
            {current ? <StatusBadge tone="primary">Current</StatusBadge> : null}
            <StatusBadge tone={status.tone}>{phase.status}</StatusBadge>
            <span className="text-sm text-muted-foreground">
              {claims.length} {claims.length === 1 ? "claim" : "claims"}
            </span>
            <Button variant="outline" size="sm" aria-label={`Journal for phase ${phase.number}`} aria-pressed={selected} onClick={onSelect}>
              Journal
            </Button>
          </span>
        </div>
        <CollapsibleContent className="flex flex-col gap-3 pl-6">
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
            <Field label="Status">
              {phase.status}
              {status.meaning ? ` (${status.meaning})` : ""}
            </Field>
            <Field label="Claims">{claims.length ? <span className="font-mono text-sm break-all">{claims.join(", ")}</span> : "None"}</Field>
            <Field label="Files">{phase.files.length ? <span className="font-mono text-sm break-all">{phase.files.join(", ")}</span> : "None listed"}</Field>
            <Field label="Depends on">{phase.depends_on.length ? phase.depends_on.map((n) => `Phase ${n}`).join(", ") : "None"}</Field>
            <Field label="Implement job">{mono(phase.impl_job)}</Field>
            <Field label="Review job">{mono(phase.review_job)}</Field>
            <Field label="Base checkpoint">{mono(phase.base_checkpoint)}</Field>
            <Field label="Implement checkpoint">{mono(phase.impl_checkpoint)}</Field>
            <Field label="Updated">
              <RelativeTime iso={phase.updated_at} now={now} />
            </Field>
          </dl>
          {steps.length > 0 ? <Checklist steps={steps} /> : null}
        </CollapsibleContent>
      </Collapsible>
    </li>
  );
}

/** Open phases first-class; done phases fold into one group that opens on demand. */
export function PhaseTimeline({ board, now, selected, onSelect }: PhaseTimelineProps) {
  const [open, setOpen] = useState(() => defaultOpenPhases(board));
  const openKey = [...defaultOpenPhases(board)].join(",");
  const [seenKey, setSeenKey] = useState(openKey);
  if (seenKey !== openKey) {
    // A phase that becomes current, blocked, or active opens; phases the user opened stay open.
    setSeenKey(openKey);
    setOpen((prev) => new Set([...prev, ...defaultOpenPhases(board)]));
  }
  const [doneOpen, setDoneOpen] = useState(false);
  const current = currentPhaseOf(board);
  const progress = phaseProgress(board.phases);
  const checklist = checklistOf(board);
  const sorted = [...board.phases].sort((a, b) => a.number - b.number);
  const done = sorted.filter(isDonePhase);
  const rest = sorted.filter((phase) => !isDonePhase(phase));
  const toggle = (number: number, next: boolean) =>
    setOpen((prev) => {
      const copy = new Set(prev);
      if (next) copy.add(number);
      else copy.delete(number);
      return copy;
    });
  const item = (phase: BoardPhase) => {
    const isCurrent = current?.number === phase.number;
    return (
      <PhaseItem
        key={phase.number}
        phase={phase}
        claims={board.claims[String(phase.number)] ?? []}
        current={isCurrent}
        // The checklist tracks the current phase only; an entry may name its phase.
        steps={isCurrent ? checklist.filter((step) => step.phase === null || step.phase === phase.number) : []}
        open={open.has(phase.number)}
        onOpenChange={(next) => toggle(phase.number, next)}
        selected={selected === phase.number}
        onSelect={() => onSelect(phase.number)}
        now={now}
      />
    );
  };
  return (
    <section id="board-phases" tabIndex={-1} aria-labelledby="board-phases-heading" className="flex min-w-0 flex-col gap-4 rounded-lg bg-card p-4 shadow-card sm:p-5">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 id="board-phases-heading" className={HEADING}>
          Phases
        </h2>
        <p className="text-sm text-muted-foreground">{progress.total === 0 ? "No phases yet" : `${progress.done} of ${progress.total} done`}</p>
      </div>
      {done.length > 0 ? (
        <Collapsible open={doneOpen} onOpenChange={setDoneOpen} className="flex flex-col gap-3 rounded-md border border-border p-3">
          <CollapsibleTrigger className="min-h-10 rounded-md text-base font-semibold">
            <Chevron />
            <span>Completed phases ({done.length})</span>
            <span className="min-w-0 truncate text-sm font-normal text-muted-foreground">{done.map((phase) => phase.number).join(", ")}</span>
          </CollapsibleTrigger>
          <CollapsibleContent>
            <ol aria-label="Completed phases" className="flex flex-col gap-2">
              {done.map(item)}
            </ol>
          </CollapsibleContent>
        </Collapsible>
      ) : null}
      {rest.length > 0 ? (
        <ol aria-label="Phase timeline" className="flex flex-col gap-2">
          {rest.map(item)}
        </ol>
      ) : progress.total > 0 ? (
        <p className="text-sm">Every phase is done.</p>
      ) : null}
    </section>
  );
}
