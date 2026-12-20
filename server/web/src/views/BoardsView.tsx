import { Fragment, type ReactNode, useState } from "react";
import { Button } from "@/components/ui/button";
import type { BoardCheckpoint, BoardDetail, BoardDiff, BoardPhase, BoardPost, BoardSummary, JournalJob, JournalPost } from "../api";
import { Markdown } from "../components/Markdown";
import { usePhaseJournal } from "../hooks/queries";
import { useMediaQuery } from "../hooks/useMediaQuery";
import { boardPath } from "../router";

export type DiffRange = { base: string; target: string };

export type BoardsViewProps = {
  detail: BoardDetail | null;
  detailLoading?: boolean;
  detailError?: string | null;
  diff: BoardDiff | null;
  diffLoading?: boolean;
  diffError?: string | null;
  onDiff: (range: DiffRange) => void;
  onNavigate: (path: string) => void;
};

const BACK_PATH = "/dashboard/";
const SECTION = "flex flex-col gap-3 rounded-lg bg-card p-5 shadow-card";
const HEADING = "text-lg font-semibold tracking-tight";

function InAppLink({ href, onNavigate, className, children }: { href: string; onNavigate: (path: string) => void; className?: string; children: ReactNode }) {
  return (
    <a
      href={href}
      className={className ?? "font-medium underline-offset-4 hover:underline"}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
        e.preventDefault();
        onNavigate(href);
      }}
    >
      {children}
    </a>
  );
}

function Alert({ message }: { message: string | null | undefined }) {
  return message ? (
    <p role="alert" className="text-sm text-destructive">
      {message}
    </p>
  ) : null;
}

const authorOf = (post: BoardPost) => (post.author_job_id ? `job ${post.author_job_id}` : post.author_kind);

/** The boards grouped by project. `headingLevel` is the level of the Boards heading; project headings are one level lower. */
export function BoardList({
  boards,
  loading,
  error,
  headingLevel,
  onNavigate,
}: {
  boards: BoardSummary[] | null;
  loading?: boolean;
  error?: string | null;
  headingLevel: 1 | 2;
  onNavigate: (path: string) => void;
}) {
  const groups = new Map<string, BoardSummary[]>();
  for (const board of [...(boards ?? [])].sort((a, b) => a.project.localeCompare(b.project) || a.slug.localeCompare(b.slug))) {
    groups.set(board.project, [...(groups.get(board.project) ?? []), board]);
  }
  const Title = `h${headingLevel}` as const;
  const ProjectTitle = `h${headingLevel + 1}` as "h2" | "h3";
  return (
    <section aria-labelledby="boards-heading" className="flex flex-col gap-4">
      <Title id="boards-heading" className={headingLevel === 1 ? "text-2xl font-semibold tracking-tight" : HEADING}>
        Boards
      </Title>
      <Alert message={error} />
      {loading && !boards ? <p className="text-sm text-muted-foreground">Loading boards</p> : null}
      {boards && boards.length === 0 ? <p className="text-sm text-muted-foreground">No boards yet. A plan run creates one.</p> : null}
      {[...groups].map(([project, items], index) => (
        <section key={project} aria-labelledby={`board-project-${index}`} className={SECTION}>
          <ProjectTitle id={`board-project-${index}`} className="break-all font-mono text-sm">
            {project || "Unknown project"}
          </ProjectTitle>
          <ul className="flex flex-col divide-y divide-border">
            {items.map((board) => (
              <li key={board.id} className="flex flex-wrap items-center justify-between gap-2 py-2">
                <InAppLink href={boardPath(board.id)} onNavigate={onNavigate}>
                  {board.slug}
                </InAppLink>
                <span className="text-sm text-muted-foreground">
                  {board.status}
                  {board.current_phase != null ? ` · Phase ${board.current_phase}` : ""}
                </span>
              </li>
            ))}
          </ul>
        </section>
      ))}
    </section>
  );
}

const NOT_SET = "Not set";

function Phases({ phases, claims, selected, onSelect }: { phases: BoardPhase[]; claims: Record<string, string[]>; selected: number | null; onSelect: (phase: number) => void }) {
  const wide = useMediaQuery("(min-width: 40rem)");
  const claimed = (phase: BoardPhase) => (claims[String(phase.number)] ?? []).join(", ") || "None";
  const journalButton = (phase: BoardPhase) => (
    <Button variant="outline" size="sm" aria-label={`Journal for phase ${phase.number}`} aria-pressed={selected === phase.number} onClick={() => onSelect(phase.number)}>
      Journal
    </Button>
  );
  return (
    <section aria-labelledby="board-phases-heading" className={SECTION}>
      <h2 id="board-phases-heading" className={HEADING}>
        Phases
      </h2>
      {wide ? (
        <table className="w-full text-left text-sm">
          <caption className="sr-only">Phases</caption>
          <thead className="text-muted-foreground">
            <tr>
              <th scope="col" className="py-1 pr-4 font-medium">
                Phase
              </th>
              <th scope="col" className="py-1 pr-4 font-medium">
                Title
              </th>
              <th scope="col" className="py-1 pr-4 font-medium">
                Status
              </th>
              <th scope="col" className="py-1 pr-4 font-medium">
                Claims
              </th>
              <th scope="col" className="py-1 font-medium">
                Journal
              </th>
            </tr>
          </thead>
          <tbody>
            {phases.map((phase) => (
              <tr key={phase.number} className="border-t border-border align-top">
                <th scope="row" className="py-2 pr-4 font-medium">
                  {phase.number}
                </th>
                <td className="py-2 pr-4">{phase.title}</td>
                <td className="py-2 pr-4">{phase.status}</td>
                <td className="break-all py-2 pr-4 font-mono text-xs">{claimed(phase)}</td>
                <td className="py-2">{journalButton(phase)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <ul className="flex flex-col divide-y divide-border">
          {phases.map((phase) => (
            <li key={phase.number} className="flex flex-col gap-1 py-2 text-sm">
              <span className="font-medium">
                Phase {phase.number}: {phase.title}
              </span>
              <span className="text-muted-foreground">{phase.status}</span>
              <span className="break-all font-mono text-xs">Claims: {claimed(phase)}</span>
              <span>{journalButton(phase)}</span>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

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
            <td className="py-2 pr-4">{job.agent}</td>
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

function PhaseJournalSection({ boardId, phase }: { boardId: string; phase: number }) {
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
    <section aria-labelledby="board-journal-heading" className={SECTION}>
      <h2 id="board-journal-heading" className={HEADING}>
        Phase {phase} journal
      </h2>
      <Alert message={query.error ? query.error.message : null} />
      {query.isLoading ? <p className="text-sm text-muted-foreground">Loading journal</p> : null}
      {journal ? (
        <>
          <p className="text-sm text-muted-foreground">{journal.phase.title}</p>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
            {fields.map(([label, value]) => (
              <Fragment key={label}>
                <dt className="text-muted-foreground">{label}</dt>
                <dd className="break-words">{value ?? NOT_SET}</dd>
              </Fragment>
            ))}
          </dl>
          <h3 className="text-sm font-semibold">Jobs</h3>
          <JournalJobs jobs={journal.jobs} />
          <h3 className="text-sm font-semibold">Post headers</h3>
          <JournalPosts posts={journal.posts} />
        </>
      ) : null}
    </section>
  );
}

function PhasesAndJournal({ board }: { board: BoardDetail["board"] }) {
  const [selected, setSelected] = useState<number | null>(null);
  return (
    <>
      <Phases phases={board.phases} claims={board.claims} selected={selected} onSelect={setSelected} />
      {selected !== null ? <PhaseJournalSection boardId={board.id} phase={selected} /> : null}
    </>
  );
}

function Posts({ posts }: { posts: BoardPost[] }) {
  return (
    <section aria-labelledby="board-posts-heading" className={SECTION}>
      <h2 id="board-posts-heading" className={HEADING}>
        Posts
      </h2>
      {posts.length === 0 ? <p className="text-sm text-muted-foreground">No posts yet.</p> : null}
      <ol aria-label="Post timeline" className="flex flex-col gap-3">
        {posts.map((post) => (
          <li key={post.id}>
            <article aria-labelledby={`board-post-${post.id}`} className="flex flex-col gap-2 rounded-md border border-border p-3">
              <header className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
                <h3 id={`board-post-${post.id}`} className="text-sm font-semibold">
                  {post.kind} from {authorOf(post)}
                </h3>
                <span className="text-xs text-muted-foreground">
                  Post {post.id} · {post.phase == null ? "Whole board" : `Phase ${post.phase}`} · {post.created_at}
                </span>
                {post.mentions.length > 0 ? <span className="text-xs text-muted-foreground">To {post.mentions.join(", ")}</span> : null}
              </header>
              <Markdown text={post.body} />
            </article>
          </li>
        ))}
      </ol>
    </section>
  );
}

function checkpointName(item: BoardCheckpoint) {
  return `${item.label}${item.phase == null ? "" : ` (phase ${item.phase})`} · ${item.created_at}`;
}

function Checkpoints({
  boardId,
  checkpoints,
  diff,
  diffLoading,
  diffError,
  onDiff,
}: { boardId: string; checkpoints: BoardCheckpoint[] } & Pick<BoardsViewProps, "diff" | "diffLoading" | "diffError" | "onDiff">) {
  const first = checkpoints[0]?.id ?? "";
  const last = checkpoints[checkpoints.length - 1]?.id ?? "";
  return (
    <section aria-labelledby="board-checkpoints-heading" className={SECTION}>
      <h2 id="board-checkpoints-heading" className={HEADING}>
        Checkpoints
      </h2>
      {checkpoints.length === 0 ? (
        <p className="text-sm text-muted-foreground">No checkpoints yet.</p>
      ) : (
        <ul className="flex flex-col divide-y divide-border text-sm">
          {checkpoints.map((item) => (
            <li key={item.id} className="flex flex-wrap justify-between gap-2 py-2">
              <span className="font-medium">{checkpointName(item)}</span>
              <span className="text-muted-foreground">
                {item.files.toLocaleString("en-US")} files · {item.bytes.toLocaleString("en-US")} bytes
              </span>
            </li>
          ))}
        </ul>
      )}
      <form
        key={`${boardId}-${first}-${last}`}
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          const data = new FormData(e.currentTarget);
          onDiff({ base: String(data.get("base") ?? ""), target: String(data.get("target") ?? "") });
        }}
      >
        <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
          Base checkpoint
          <select name="base" defaultValue={first} className="min-h-10 w-full min-w-0 rounded-md border border-border bg-background px-2">
            {checkpoints.map((item) => (
              <option key={item.id} value={item.id}>
                {checkpointName(item)}
              </option>
            ))}
          </select>
        </label>
        <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
          Target checkpoint
          <select name="target" defaultValue={last} className="min-h-10 w-full min-w-0 rounded-md border border-border bg-background px-2">
            {checkpoints.map((item) => (
              <option key={item.id} value={item.id}>
                {checkpointName(item)}
              </option>
            ))}
          </select>
        </label>
        <Button type="submit" disabled={checkpoints.length < 2}>
          Show diff
        </Button>
      </form>
      <Alert message={diffError} />
      {diffLoading ? <p className="text-sm text-muted-foreground">Loading diff</p> : null}
      {diff ? (
        <section aria-labelledby="board-diff-heading" className="flex flex-col gap-2">
          <h3 id="board-diff-heading" className="text-sm font-semibold">
            Diff
          </h3>
          {diff.changed.length === 0 ? <p className="text-sm text-muted-foreground">No changed files.</p> : null}
          <ul className="flex flex-col gap-1 font-mono text-xs">
            {diff.changed.map((item) => (
              <li key={item.path} className="break-all">
                {item.status} {item.path}
                {item.binary ? " (binary)" : ""}
              </li>
            ))}
          </ul>
          {diff.truncated ? <p className="text-sm text-warning-foreground">The patch is cut at 256 KiB.</p> : null}
          {diff.patch ? <pre className="max-h-[32rem] overflow-auto rounded-md bg-muted p-3 font-mono text-xs whitespace-pre">{diff.patch}</pre> : null}
        </section>
      ) : null}
    </section>
  );
}

function BoardPage({ detail, detailLoading, detailError, diff, diffLoading, diffError, onDiff, onNavigate }: BoardsViewProps) {
  const back = (
    <InAppLink href={BACK_PATH} onNavigate={onNavigate} className="text-sm text-muted-foreground underline-offset-4 hover:underline">
      Overview
    </InAppLink>
  );
  if (!detail) {
    return (
      <>
        {back}
        <h1 className="text-2xl font-semibold tracking-tight">Board</h1>
        <Alert message={detailError} />
        {detailLoading ? <p className="text-sm text-muted-foreground">Loading board</p> : null}
      </>
    );
  }
  const { board, posts, checkpoints } = detail;
  const nextAction = typeof board.state.next_action === "string" ? board.state.next_action : null;
  return (
    <>
      {back}
      <header className="flex flex-col gap-1">
        <h1 className="text-2xl font-semibold tracking-tight">{board.slug}</h1>
        <p className="break-all font-mono text-xs text-muted-foreground">{board.project}</p>
      </header>
      <Alert message={detailError} />
      <section aria-labelledby="board-state-heading" className={SECTION}>
        <h2 id="board-state-heading" className={HEADING}>
          State
        </h2>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
          <dt className="text-muted-foreground">Status</dt>
          <dd>{board.status}</dd>
          <dt className="text-muted-foreground">Revision</dt>
          <dd>{board.revision}</dd>
          <dt className="text-muted-foreground">Current phase</dt>
          <dd>{board.current_phase ?? "None"}</dd>
          {nextAction ? (
            <>
              <dt className="text-muted-foreground">Next action</dt>
              <dd>{nextAction}</dd>
            </>
          ) : null}
        </dl>
      </section>
      <PhasesAndJournal key={board.id} board={board} />
      <Posts posts={posts} />
      <Checkpoints boardId={board.id} checkpoints={checkpoints} diff={diff} diffLoading={diffLoading} diffError={diffError} onDiff={onDiff} />
    </>
  );
}

export function BoardsView(props: BoardsViewProps) {
  return (
    <main className="mx-auto flex w-full max-w-[1600px] flex-col gap-4 px-4 py-4 sm:px-6">
      <BoardPage {...props} />
    </main>
  );
}
