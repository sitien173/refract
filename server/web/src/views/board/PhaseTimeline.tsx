import { type ReactNode, useState } from "react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import type { BoardJob, BoardPhase } from "../../api";
import {
  type Board,
  boardJobHeading,
  type ChecklistStep,
  checklistOf,
  currentPhaseOf,
  isDonePhase,
  jobTone,
  NOT_SET,
  phaseProgress,
  phaseStatusInfo,
  sortBoardJobs,
  UNKNOWN,
} from "../../lib/board";
import { jobPath } from "../../router";
import { Chevron, HEADING, InAppLink, RelativeTime, SessionValue, StatusBadge, SUBHEADING } from "./common";
import { type JobCounts, phaseMeaning } from "./SummaryStrip";

export type PhaseTimelineProps = {
  board: Board;
  jobs: BoardJob[] | null | undefined;
  selected: number | null;
  onSelect: (phase: number) => void;
};

/** Open phases first-class; done phases fold into one group that opens on demand. */
export function PhaseTimeline({ board, jobs, selected, onSelect }: PhaseTimelineProps) {
  const sorted = [...board.phases].sort((a, b) => a.number - b.number);
  const done = sorted.filter(isDonePhase);
  const rest = sorted.filter((phase) => !isDonePhase(phase));
  const [doneOpen, setDoneOpen] = useState(() => done.some((phase) => phase.number === selected));
  const current = currentPhaseOf(board);
  const progress = phaseProgress(board.phases);
  const item = (phase: BoardPhase) => {
    const count = jobs?.filter((job) => job.phase === phase.number).length;
    const metaId = `board-phase-${phase.number}-meta`;
    return (
      <li key={phase.number}>
        <button
          type="button"
          aria-label={`Phase ${phase.number}: ${phase.title}`}
          aria-describedby={metaId}
          aria-current={selected === phase.number ? "true" : undefined}
          onClick={() => onSelect(phase.number)}
          className="flex w-full min-w-0 flex-col gap-1 rounded-md px-2 py-2 text-left text-sm hover:bg-accent aria-[current]:bg-accent"
        >
          <span className="flex min-w-0 gap-2">
            <span className="shrink-0 font-semibold tabular-nums">Phase {phase.number}</span>
            <span className="min-w-0 break-words">{phase.title}</span>
          </span>
          <span id={metaId} className="flex flex-wrap items-center gap-2 text-muted-foreground">
            <StatusBadge tone={phaseStatusInfo(phase.status).tone}>{phase.status}</StatusBadge>
            {current?.number === phase.number ? <StatusBadge tone="primary">Current</StatusBadge> : null}
            {count === undefined ? null : (
              <span>
                {count} {count === 1 ? "job" : "jobs"}
              </span>
            )}
          </span>
        </button>
      </li>
    );
  };
  return (
    <section id="board-phases" tabIndex={-1} aria-label="Phase timeline" className="flex min-w-0 flex-col gap-3 border-t border-border pt-4">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className={HEADING}>Phases</h2>
        <p className="text-sm text-muted-foreground">{progress.total === 0 ? "No phases yet" : `${progress.done} of ${progress.total} done`}</p>
      </div>
      {done.length > 0 ? (
        <Collapsible open={doneOpen} onOpenChange={setDoneOpen} className="flex flex-col gap-1 border-b border-border pb-2">
          <CollapsibleTrigger className="min-h-10 rounded-md text-sm font-semibold">
            <Chevron />
            <span>Completed phases ({done.length})</span>
            <span className="min-w-0 truncate font-normal text-muted-foreground">{done.map((phase) => phase.number).join(", ")}</span>
          </CollapsibleTrigger>
          <CollapsibleContent>
            <ol aria-label="Completed phases" className="flex flex-col divide-y divide-border">
              {done.map(item)}
            </ol>
          </CollapsibleContent>
        </Collapsible>
      ) : null}
      {rest.length > 0 ? (
        <ol aria-label="Open phases" className="flex flex-col divide-y divide-border">
          {rest.map(item)}
        </ol>
      ) : progress.total > 0 ? (
        <p className="text-sm">Every phase is done.</p>
      ) : null}
    </section>
  );
}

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

type JobListProps = { label: string; board: Board; jobs: BoardJob[]; now: number; onNavigate: (path: string) => void };

/** Each job in one compact block: the console link and state, then its facts, claims, and worker session. */
export function BoardJobList({ label, board, jobs, now, onNavigate }: JobListProps) {
  return (
    <ol aria-label={label} className="flex flex-col divide-y divide-border text-sm">
      {sortBoardJobs(jobs).map((job) => {
        const claims = job.phase == null ? null : (board.claims[String(job.phase)] ?? []);
        return (
          <li key={job.id} className="flex min-w-0 flex-col gap-1 py-2">
            <span className="flex flex-wrap items-center gap-2">
              <InAppLink href={jobPath(job.id)} onNavigate={onNavigate} className="min-w-0 font-semibold break-words underline-offset-4 hover:underline">
                {job.title?.trim() || boardJobHeading(job, board.phases)}
              </InAppLink>
              <StatusBadge tone={jobTone(job.state)}>{job.state || UNKNOWN}</StatusBadge>
            </span>
            <span className="flex flex-wrap gap-x-3 text-muted-foreground">
              <span>{job.agent || UNKNOWN}</span>
              <span>Target {job.target ?? UNKNOWN}</span>
              <span>Model {job.model ?? UNKNOWN}</span>
              <span>Started {job.started_at ? <RelativeTime iso={job.started_at} now={now} /> : job.state === "queued" ? "not yet" : UNKNOWN}</span>
              {job.finished_at ? (
                <span>
                  Finished <RelativeTime iso={job.finished_at} now={now} />
                </span>
              ) : null}
              {job.failure_kind ? <span className="text-destructive">Failure {job.failure_kind}</span> : null}
            </span>
            {claims === null ? null : <span className="break-all text-muted-foreground">Claims {claims.length ? claims.join(", ") : "None"}</span>}
            {job.backend_session_id === undefined ? null : (
              <span className="flex min-w-0 items-center gap-1 text-muted-foreground">
                Session <SessionValue id={job.backend_session_id} />
              </span>
            )}
          </li>
        );
      })}
    </ol>
  );
}

type PhaseDetailProps = { board: Board; phase: BoardPhase; jobs: BoardJob[] | null | undefined; counts: JobCounts | null; now: number; onNavigate: (path: string) => void };

/** The selected phase: its status, records, steps, and jobs. */
export function PhaseDetail({ board, phase, jobs, counts, now, onNavigate }: PhaseDetailProps) {
  const claims = board.claims[String(phase.number)] ?? [];
  const meaning = phaseMeaning(phase.status, counts);
  const current = currentPhaseOf(board)?.number === phase.number;
  // The checklist tracks the current phase only; an entry may name its phase.
  const steps = current ? checklistOf(board).filter((step) => step.phase === null || step.phase === phase.number) : [];
  const own = jobs?.filter((job) => job.phase === phase.number);
  return (
    <section aria-labelledby="board-phase-heading" className="flex min-w-0 flex-col gap-3 border-t border-border pt-4">
      <h2 id="board-phase-heading" className={`${HEADING} break-words`}>
        Phase {phase.number}: {phase.title}
      </h2>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
        <Field label="Status">
          {phase.status}
          {meaning ? ` (${meaning})` : ""}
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
      <h3 className={SUBHEADING}>Jobs</h3>
      {!own ? (
        <p className="text-sm text-muted-foreground">This server does not list board jobs. The phase journal lists the jobs of this phase.</p>
      ) : own.length === 0 ? (
        <p className="text-sm text-muted-foreground">No jobs for this phase yet.</p>
      ) : (
        <BoardJobList label="Phase jobs" board={board} jobs={own} now={now} onNavigate={onNavigate} />
      )}
    </section>
  );
}
