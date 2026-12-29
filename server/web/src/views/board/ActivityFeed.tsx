import { type ChangeEvent, useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import type { BoardJob, BoardPost } from "../../api";
import { Markdown } from "../../components/Markdown";
import { useMediaQuery } from "../../hooks/useMediaQuery";
import {
  ALL,
  authorLabel,
  type Board,
  type BoardJobIndex,
  filterPosts,
  formatExact,
  indexBoardJobs,
  latestCoordinatorPost,
  type PostFilter,
  type PostOrder,
  phaseLabel,
  postFilterOptions,
  postJob,
  postKindTone,
  postPreview,
  UNKNOWN,
  WHOLE_BOARD,
} from "../../lib/board";
import { shortJobId } from "../../lib/jobs";
import { jobPath } from "../../router";
import { HEADING, InAppLink, RelativeTime, SECTION, SELECT, SessionValue, StatusBadge, SUBHEADING } from "./common";

export type ActivityFeedProps = {
  board: Board;
  posts: BoardPost[];
  /** The board jobs, so a post by one of them names its worker. Older servers send none. */
  jobs: BoardJob[] | null | undefined;
  now: number;
  selectedId: number | null;
  onSelect: (id: number) => void;
  onNavigate: (path: string) => void;
};

const NO_FILTER: PostFilter = { phase: ALL, author: ALL, kind: ALL };
const ORDERS: [PostOrder, string][] = [
  ["newest", "Newest first"],
  ["oldest", "Oldest first"],
];

/** "Job 3f2a91c0 · Session 7b1e0d44" with each full ID on hover; no session part when none was recorded. */
function WorkerIds({ job }: { job: BoardJob }) {
  return (
    <>
      {" · "}
      <span title={job.id}>Job {shortJobId(job.id)}</span>
      {job.backend_session_id ? (
        <>
          {" · "}
          <span title={job.backend_session_id}>Session {shortJobId(job.backend_session_id)}</span>
        </>
      ) : null}
    </>
  );
}

type PostDetailProps = { post: BoardPost; board: Board; jobs: BoardJobIndex; now: number; hidden: boolean; onNavigate: (path: string) => void };

function PostDetail({ post, board, jobs, now, hidden, onNavigate }: PostDetailProps) {
  const titleId = `board-post-${post.id}`;
  const job = postJob(post, jobs);
  return (
    <article aria-labelledby={titleId} className="flex min-w-0 flex-col gap-3">
      <h4 id={titleId} className="text-base font-semibold break-words">
        {post.kind} from {authorLabel(post, jobs, board.phases)}
      </h4>
      {hidden ? <p className="callout">The filters hide this post in the list.</p> : null}
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm">
        <dt className="text-muted-foreground">Post</dt>
        <dd>{post.id}</dd>
        <dt className="text-muted-foreground">Phase</dt>
        <dd className="break-words">{phaseLabel(board.phases, post.phase)}</dd>
        <dt className="text-muted-foreground">Created</dt>
        <dd className="break-words">
          {formatExact(post.created_at)} (<RelativeTime iso={post.created_at} now={now} />)
        </dd>
        <dt className="text-muted-foreground">Mentions</dt>
        <dd className="break-words">{post.mentions.length > 0 ? `To ${post.mentions.join(", ")}` : "None"}</dd>
        {job ? (
          <>
            <dt className="text-muted-foreground">Agent</dt>
            <dd className="break-words">{job.agent || UNKNOWN}</dd>
            <dt className="text-muted-foreground">Job title</dt>
            <dd className="break-words">{job.title?.trim() || "Not recorded"}</dd>
            <dt className="text-muted-foreground">Job</dt>
            <dd className="min-w-0">
              <InAppLink
                href={jobPath(job.id)}
                onNavigate={onNavigate}
                className="font-mono text-sm break-all text-primary underline-offset-4 hover:underline"
                aria-label={`Open job ${job.id} in the console`}
              >
                {job.id}
              </InAppLink>
            </dd>
            {job.backend_session_id === undefined ? null : (
              <>
                <dt className="text-muted-foreground">Session</dt>
                <dd className="min-w-0">
                  <SessionValue id={job.backend_session_id} />
                </dd>
              </>
            )}
            {job.target ? (
              <>
                <dt className="text-muted-foreground">Target</dt>
                <dd className="break-words">{job.target}</dd>
              </>
            ) : null}
            {job.model ? (
              <>
                <dt className="text-muted-foreground">Model</dt>
                <dd className="break-words">{job.model}</dd>
              </>
            ) : null}
          </>
        ) : null}
      </dl>
      <div className="min-w-0 border-t border-border pt-3">
        <Markdown text={post.body} />
      </div>
    </article>
  );
}

/** Posts as a filterable feed, with the full selected post beside it on wide screens and below it on narrow ones. */
export function ActivityFeed({ board, posts, jobs, now, selectedId, onSelect, onNavigate }: ActivityFeedProps) {
  const [filter, setFilter] = useState<PostFilter>(NO_FILTER);
  const [order, setOrder] = useState<PostOrder>("newest");
  // The `2xl` breakpoint of the grid below. Under it the selected post is below the list, out of view for a long list.
  const beside = useMediaQuery("(min-width: 96rem)");
  const jobIndex = useMemo(() => indexBoardJobs(jobs), [jobs]);
  const options = useMemo(() => postFilterOptions(posts, jobIndex, board.phases), [posts, jobIndex, board.phases]);
  const shown = useMemo(() => filterPosts(posts, filter, order), [posts, filter, order]);
  const chosen = (selectedId === null ? null : posts.find((post) => post.id === selectedId)) ?? shown[0] ?? null;
  const hidden = chosen !== null && !shown.some((post) => post.id === chosen.id);
  const filtered = filter.phase !== ALL || filter.author !== ALL || filter.kind !== ALL;
  const latest = latestCoordinatorPost(posts);
  const showPost = (id: number) => {
    onSelect(id);
    const panel = document.getElementById("board-post-detail");
    panel?.scrollIntoView({ block: "start" });
    panel?.focus({ preventScroll: true });
  };
  const set = (key: keyof PostFilter) => (e: ChangeEvent<HTMLSelectElement>) => setFilter((prev) => ({ ...prev, [key]: e.target.value }));
  return (
    <section id="board-activity" tabIndex={-1} aria-labelledby="board-activity-heading" className={SECTION}>
      <h2 id="board-activity-heading" className={HEADING}>
        Activity
      </h2>
      <section aria-labelledby="board-coordinator-heading" className="flex flex-col gap-1">
        <h3 id="board-coordinator-heading" className={SUBHEADING}>
          Coordinator
        </h3>
        {latest ? (
          <>
            <p className="text-sm break-words">
              <span className="font-medium">Latest post: </span>
              {latest.kind} · {postPreview(latest.body)}
            </p>
            <p className="flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground">
              <span>
                Post {latest.id} · {phaseLabel(board.phases, latest.phase)} · <RelativeTime iso={latest.created_at} now={now} />
              </span>
              <button type="button" className="font-medium text-primary underline-offset-4 hover:underline" onClick={() => showPost(latest.id)}>
                Show post {latest.id}
              </button>
            </p>
          </>
        ) : (
          <p className="text-sm text-muted-foreground">No Coordinator posts yet.</p>
        )}
      </section>
      {posts.length === 0 ? (
        <p className="text-sm text-muted-foreground">No posts yet.</p>
      ) : (
        <>
          <fieldset className="flex flex-wrap items-end gap-3">
            <legend className="sr-only">Filter posts</legend>
            <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
              Phase
              <select value={filter.phase} onChange={set("phase")} className={SELECT}>
                <option value={ALL}>All phases</option>
                {options.hasBoardPosts ? <option value={WHOLE_BOARD}>Whole board</option> : null}
                {options.phases.map((number) => (
                  <option key={number} value={String(number)}>
                    {phaseLabel(board.phases, number)}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
              Author
              <select value={filter.author} onChange={set("author")} className={SELECT}>
                <option value={ALL}>All authors</option>
                {options.authors.map((author) => (
                  <option key={author.key} value={author.key}>
                    {author.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex w-full min-w-0 flex-col gap-1 text-sm sm:w-auto">
              Kind
              <select value={filter.kind} onChange={set("kind")} className={SELECT}>
                <option value={ALL}>All kinds</option>
                {options.kinds.map((kind) => (
                  <option key={kind} value={kind}>
                    {kind}
                  </option>
                ))}
              </select>
            </label>
            <div role="radiogroup" aria-label="Post order" className="flex min-h-10 overflow-hidden rounded-md border border-input text-sm">
              {ORDERS.map(([value, label]) => (
                <label
                  key={value}
                  className={`flex cursor-pointer items-center px-3 has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-ring ${order === value ? "bg-primary text-primary-foreground" : "bg-card hover:bg-accent"}`}
                >
                  <input type="radio" name="board-post-order" value={value} checked={order === value} onChange={() => setOrder(value)} className="sr-only" />
                  {label}
                </label>
              ))}
            </div>
            {filtered ? (
              <Button variant="ghost" className="min-h-10" onClick={() => setFilter(NO_FILTER)}>
                Clear filters
              </Button>
            ) : null}
          </fieldset>
          <p role="status" className="text-sm text-muted-foreground">
            Showing {shown.length} of {posts.length} posts
          </p>
          <div className="grid min-w-0 grid-cols-1 gap-4 2xl:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
            {shown.length === 0 ? (
              <p className="text-sm">No posts match these filters.</p>
            ) : (
              <ol aria-label="Post timeline" className="flex max-h-[40rem] min-w-0 flex-col gap-2 overflow-y-auto pr-1">
                {shown.map((post) => {
                  const active = chosen?.id === post.id;
                  const job = postJob(post, jobIndex);
                  return (
                    <li key={post.id}>
                      <button
                        type="button"
                        aria-pressed={active}
                        onClick={() => (beside ? onSelect(post.id) : showPost(post.id))}
                        className={`flex w-full min-w-0 flex-col gap-1 rounded-md border p-3 text-left text-sm hover:bg-accent ${active ? "border-primary bg-primary/5" : "border-border"}`}
                      >
                        <span className="flex flex-wrap items-center gap-2">
                          <StatusBadge tone={postKindTone(post.kind)}>{post.kind}</StatusBadge>
                          <span className="min-w-0 font-semibold break-words">{authorLabel(post, jobIndex, board.phases)}</span>
                        </span>
                        <span className="break-words">{postPreview(post.body)}</span>
                        <span className="break-words text-muted-foreground">
                          Post {post.id} · {post.phase == null ? "Whole board" : `Phase ${post.phase}`} · <RelativeTime iso={post.created_at} now={now} />
                          {job ? <WorkerIds job={job} /> : null}
                        </span>
                      </button>
                    </li>
                  );
                })}
              </ol>
            )}
            <section id="board-post-detail" aria-labelledby="board-post-detail-heading" tabIndex={-1} className="flex min-w-0 flex-col gap-3 rounded-md bg-background p-3 sm:p-4">
              <h3 id="board-post-detail-heading" className={SUBHEADING}>
                Selected post
              </h3>
              {chosen ? (
                <PostDetail post={chosen} board={board} jobs={jobIndex} now={now} hidden={hidden} onNavigate={onNavigate} />
              ) : (
                <p className="text-sm">Choose a post to read it in full.</p>
              )}
            </section>
          </div>
        </>
      )}
    </section>
  );
}
