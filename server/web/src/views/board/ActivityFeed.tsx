import { type ChangeEvent, useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import type { BoardPost } from "../../api";
import { Markdown } from "../../components/Markdown";
import {
  ALL,
  authorLabel,
  type Board,
  filterPosts,
  formatExact,
  type PostFilter,
  type PostOrder,
  phaseLabel,
  postFilterOptions,
  postPreview,
  type Tone,
  WHOLE_BOARD,
} from "../../lib/board";
import { HEADING, RelativeTime, SELECT, StatusBadge, SUBHEADING } from "./common";

export type ActivityFeedProps = {
  board: Board;
  posts: BoardPost[];
  now: number;
  selectedId: number | null;
  onSelect: (id: number) => void;
};

const KIND_TONE: Record<string, Tone> = { decision: "primary", question: "warning", answer: "primary", result: "success", review: "primary" };
const kindTone = (kind: string): Tone => KIND_TONE[kind] ?? "muted";

const NO_FILTER: PostFilter = { phase: ALL, author: ALL, kind: ALL };
const ORDERS: [PostOrder, string][] = [
  ["newest", "Newest first"],
  ["oldest", "Oldest first"],
];

function PostDetail({ post, board, now, hidden }: { post: BoardPost; board: Board; now: number; hidden: boolean }) {
  const titleId = `board-post-${post.id}`;
  return (
    <article aria-labelledby={titleId} className="flex min-w-0 flex-col gap-3">
      <h4 id={titleId} className="text-base font-semibold break-words">
        {post.kind} from {authorLabel(post)}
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
      </dl>
      <div className="min-w-0 rounded-md border border-border p-3">
        <Markdown text={post.body} />
      </div>
    </article>
  );
}

/** Posts as a filterable feed, with the full selected post beside it on wide screens and below it on narrow ones. */
export function ActivityFeed({ board, posts, now, selectedId, onSelect }: ActivityFeedProps) {
  const [filter, setFilter] = useState<PostFilter>(NO_FILTER);
  const [order, setOrder] = useState<PostOrder>("newest");
  const options = useMemo(() => postFilterOptions(posts), [posts]);
  const shown = useMemo(() => filterPosts(posts, filter, order), [posts, filter, order]);
  const chosen = (selectedId === null ? null : posts.find((post) => post.id === selectedId)) ?? shown[0] ?? null;
  const hidden = chosen !== null && !shown.some((post) => post.id === chosen.id);
  const filtered = filter.phase !== ALL || filter.author !== ALL || filter.kind !== ALL;
  const set = (key: keyof PostFilter) => (e: ChangeEvent<HTMLSelectElement>) => setFilter((prev) => ({ ...prev, [key]: e.target.value }));
  return (
    <section id="board-activity" tabIndex={-1} aria-labelledby="board-activity-heading" className="flex min-w-0 flex-col gap-4 rounded-lg bg-card p-4 shadow-card sm:p-5">
      <h2 id="board-activity-heading" className={HEADING}>
        Activity
      </h2>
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
          <div className="grid min-w-0 grid-cols-1 gap-4 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
            {shown.length === 0 ? (
              <p className="text-sm">No posts match these filters.</p>
            ) : (
              <ol aria-label="Post timeline" className="flex max-h-[40rem] min-w-0 flex-col gap-2 overflow-y-auto pr-1">
                {shown.map((post) => {
                  const active = chosen?.id === post.id;
                  return (
                    <li key={post.id}>
                      <button
                        type="button"
                        aria-pressed={active}
                        onClick={() => onSelect(post.id)}
                        className={`flex w-full min-w-0 flex-col gap-1 rounded-md border p-3 text-left text-sm hover:bg-accent ${active ? "border-primary bg-primary/5" : "border-border"}`}
                      >
                        <span className="flex flex-wrap items-center gap-2">
                          <StatusBadge tone={kindTone(post.kind)}>{post.kind}</StatusBadge>
                          <span className="font-semibold break-all">{authorLabel(post)}</span>
                        </span>
                        <span className="break-words">{postPreview(post.body)}</span>
                        <span className="text-muted-foreground">
                          Post {post.id} · {post.phase == null ? "Whole board" : `Phase ${post.phase}`} · <RelativeTime iso={post.created_at} now={now} />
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
              {chosen ? <PostDetail post={chosen} board={board} now={now} hidden={hidden} /> : <p className="text-sm">Choose a post to read it in full.</p>}
            </section>
          </div>
        </>
      )}
    </section>
  );
}
