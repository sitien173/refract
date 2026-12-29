import { Fragment } from "react";
import type { JournalJob, JournalPost } from "../../api";
import { usePhaseJournal } from "../../hooks/queries";
import { useMediaQuery } from "../../hooks/useMediaQuery";
import { NOT_SET } from "../../lib/board";
import { Alert, HEADING, SECTION } from "./common";

function JournalJobs({ jobs }: { jobs: JournalJob[] }) {
  const wide = useMediaQuery("(min-width: 40rem)");
  if (jobs.length === 0) return <p className="text-sm text-muted-foreground">No jobs yet.</p>;
  if (!wide) {
    return (
      <ul aria-label="Phase jobs" className="flex flex-col divide-y divide-border text-sm">
        {jobs.map((job) => (
          <li key={job.id} className="flex flex-col gap-1 py-2">
            <span className="break-all font-medium">
              {job.id} · {job.agent} · {job.state}
            </span>
            <span className="text-muted-foreground">Model {job.model ?? NOT_SET}</span>
            <span className="text-muted-foreground">
              Started {job.started_at ?? NOT_SET} · Finished {job.finished_at ?? NOT_SET}
            </span>
          </li>
        ))}
      </ul>
    );
  }
  return (
    <table className="w-full text-left text-sm">
      <caption className="sr-only">Phase jobs</caption>
      <thead className="text-muted-foreground">
        <tr>
          {["Job", "Agent", "State", "Model", "Started", "Finished"].map((label) => (
            <th key={label} scope="col" className="py-1 pr-4 font-medium">
              {label}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {jobs.map((job) => (
          <tr key={job.id} className="border-t border-border align-top">
            <th scope="row" className="break-all py-2 pr-4 font-mono text-xs font-medium">
              {job.id}
            </th>
            <td className="break-all py-2 pr-4">{job.agent}</td>
            <td className="py-2 pr-4">{job.state}</td>
            <td className="py-2 pr-4">{job.model ?? NOT_SET}</td>
            <td className="py-2 pr-4">{job.started_at ?? NOT_SET}</td>
            <td className="py-2">{job.finished_at ?? NOT_SET}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function JournalPosts({ posts }: { posts: JournalPost[] }) {
  if (posts.length === 0) return <p className="text-sm text-muted-foreground">No posts yet.</p>;
  return (
    <ol aria-label="Phase posts" className="flex flex-col divide-y divide-border text-sm">
      {posts.map((post) => (
        <li key={post.id} className="flex flex-col gap-1 py-2">
          <span className="text-xs text-muted-foreground">
            Post {post.id} · {post.kind} from {post.author_job_id ? `job ${post.author_job_id}` : post.author_kind} · {post.created_at} · {post.size_bytes.toLocaleString("en-US")}{" "}
            bytes
          </span>
          {post.mentions.length > 0 ? <span className="text-xs text-muted-foreground">To {post.mentions.join(", ")}</span> : null}
          <span className="break-words">{post.first_line}</span>
        </li>
      ))}
    </ol>
  );
}

/** `showJobs` is false when the page already lists the board jobs of the phase. */
export function PhaseJournalSection({ boardId, phase, showJobs }: { boardId: string; phase: number; showJobs: boolean }) {
  const query = usePhaseJournal(boardId, phase);
  const journal = query.data;
  const fields: [string, string | null][] = journal
    ? [
        ["Status", journal.phase.status],
        ["Summary", journal.phase.summary],
        ["Spec status", journal.phase.spec_status],
        ["Quality status", journal.phase.quality_status],
      ]
    : [];
  return (
    <section id="board-journal" aria-labelledby="board-journal-heading" className={SECTION}>
      <h2 id="board-journal-heading" className={HEADING}>
        Phase {phase} journal
      </h2>
      <Alert message={query.error ? query.error.message : null} />
      {query.isLoading ? <p className="text-sm text-muted-foreground">Loading journal</p> : null}
      {journal ? (
        <>
          <p className="text-base font-medium">{journal.phase.title}</p>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
            {fields.map(([label, value]) => (
              <Fragment key={label}>
                <dt className="text-muted-foreground">{label}</dt>
                <dd className="break-words">{value ?? NOT_SET}</dd>
              </Fragment>
            ))}
          </dl>
          {showJobs ? (
            <>
              <h3 className="text-base font-semibold">Jobs</h3>
              <JournalJobs jobs={journal.jobs} />
            </>
          ) : null}
          <h3 className="text-base font-semibold">Post headers</h3>
          <JournalPosts posts={journal.posts} />
        </>
      ) : null}
    </section>
  );
}
