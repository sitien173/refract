import { Fragment, type ReactNode } from "react";
import type { BoardJob, BoardPost } from "../../api";
import { type Board, boardJobHeading, isActiveJob, jobTone, latestCoordinatorPost, phaseLabel, postPreview, sortBoardJobs, UNKNOWN } from "../../lib/board";
import { jobPath } from "../../router";
import { HEADING, InAppLink, RelativeTime, SessionValue, StatusBadge, SUBHEADING } from "./common";

export type AgentsSectionProps = {
  board: Board;
  jobs: BoardJob[] | null | undefined;
  posts: BoardPost[];
  now: number;
  onNavigate: (path: string) => void;
  onShowPost: (id: number) => void;
};

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <Fragment>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </Fragment>
  );
}

function JobCard({ job, board, now, onNavigate }: { job: BoardJob; board: Board; now: number; onNavigate: (path: string) => void }) {
  const claims = job.phase == null ? null : (board.claims[String(job.phase)] ?? []);
  const headingId = `board-job-${job.id}`;
  return (
    <article aria-labelledby={headingId} className="flex flex-col gap-2 rounded-md border border-border p-3">
      <header className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h4 id={headingId} className="min-w-0 text-base font-semibold break-words">
          {boardJobHeading(job, board.phases)}
        </h4>
        <StatusBadge tone={jobTone(job.state)}>{job.state || UNKNOWN}</StatusBadge>
      </header>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
        <Field label="Agent">{job.agent || UNKNOWN}</Field>
        <Field label="Target">{job.target ?? UNKNOWN}</Field>
        <Field label="Model">{job.model ?? UNKNOWN}</Field>
        <Field label="Started">{job.started_at ? <RelativeTime iso={job.started_at} now={now} /> : job.state === "queued" ? "Not started" : UNKNOWN}</Field>
        {job.finished_at ? (
          <Field label="Finished">
            <RelativeTime iso={job.finished_at} now={now} />
          </Field>
        ) : null}
        {job.failure_kind ? <Field label="Failure">{job.failure_kind}</Field> : null}
        <Field label="Claims">{claims === null ? "No phase" : claims.length === 0 ? "None" : <span className="font-mono text-sm break-all">{claims.join(", ")}</span>}</Field>
        <Field label="Job">
          <InAppLink
            href={jobPath(job.id)}
            onNavigate={onNavigate}
            className="font-mono text-sm break-all text-primary underline-offset-4 hover:underline"
            aria-label={`Open job ${job.id} in the console`}
          >
            {job.id}
          </InAppLink>
        </Field>
        {job.backend_session_id === undefined ? null : (
          <Field label="Session">
            <SessionValue id={job.backend_session_id} />
          </Field>
        )}
      </dl>
    </article>
  );
}

/** The Coordinator and each board job in plan order, oldest first; a running job keeps its place and its status badge. */
export function AgentsSection({ board, jobs, posts, now, onNavigate, onShowPost }: AgentsSectionProps) {
  const latest = latestCoordinatorPost(posts);
  const sorted = jobs ? sortBoardJobs(jobs) : [];
  const active = sorted.filter(isActiveJob).length;
  const running = sorted.filter((job) => job.state === "running").length;
  return (
    <section id="board-agents" tabIndex={-1} aria-labelledby="board-agents-heading" className="flex min-w-0 flex-col gap-4 rounded-lg bg-card p-4 shadow-card sm:p-5">
      <h2 id="board-agents-heading" className={HEADING}>
        Agents
      </h2>
      <section aria-labelledby="board-coordinator-heading" className="flex flex-col gap-2 rounded-md border border-border p-3">
        <h3 id="board-coordinator-heading" className={SUBHEADING}>
          Coordinator
        </h3>
        {latest ? (
          <>
            <p className="text-sm">
              <span className="font-medium">Latest post: </span>
              {latest.kind} · {postPreview(latest.body)}
            </p>
            <p className="flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground">
              <span>
                Post {latest.id} · {phaseLabel(board.phases, latest.phase)} · <RelativeTime iso={latest.created_at} now={now} />
              </span>
              <button type="button" className="font-medium text-primary underline-offset-4 hover:underline" onClick={() => onShowPost(latest.id)}>
                Show post {latest.id}
              </button>
            </p>
          </>
        ) : (
          <p className="text-sm text-muted-foreground">No Coordinator posts yet.</p>
        )}
      </section>
      <section aria-labelledby="board-jobs-heading" className="flex flex-col gap-3">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h3 id="board-jobs-heading" className={SUBHEADING}>
            Jobs
          </h3>
          {jobs ? (
            <p className="text-sm text-muted-foreground">
              {running} running · {active - running} queued · {sorted.length - active} finished
            </p>
          ) : null}
        </div>
        {!jobs ? (
          <p className="text-sm text-muted-foreground">This server does not list board jobs. Open a phase journal to see the jobs of one phase.</p>
        ) : sorted.length === 0 ? (
          <p className="text-sm text-muted-foreground">No jobs on this board yet.</p>
        ) : (
          <ol aria-label="Board jobs" className="grid grid-cols-1 gap-3 lg:grid-cols-2">
            {sorted.map((job) => (
              <li key={job.id} className="min-w-0">
                <JobCard job={job} board={board} now={now} onNavigate={onNavigate} />
              </li>
            ))}
          </ol>
        )}
      </section>
    </section>
  );
}
