import type { OverviewActiveJob, SessionAsk } from "../api";
import { jobPath } from "../router";
import { isNearTimeout } from "./overview";

export type AttentionKind = "ask" | "question" | "timeout";
export type AttentionItem = { id: string; kind: AttentionKind; title: string; href: string; deadlineAt: string | null };

const time = (iso: string | null) => (iso ? Date.parse(iso) : Number.POSITIVE_INFINITY);

/** What waits for the user, nearest deadline first. `now` is in milliseconds on the server clock. */
export function attentionItems(asks: SessionAsk[], jobs: OverviewActiveJob[], now: number): AttentionItem[] {
  const items: AttentionItem[] = asks.map((ask) => ({
    id: `ask:${ask.id}`,
    kind: "ask",
    title: ask.questions[0]?.question || ask.message || ask.description || "Session question",
    href: "/dashboard/",
    deadlineAt: ask.deadline_at,
  }));
  for (const job of jobs) {
    const shared = { title: job.title || job.id, href: jobPath(job.id) };
    if (job.pending_question) items.push({ ...shared, id: `question:${job.id}`, kind: "question", deadlineAt: job.pending_question.expires_at ?? null });
    if (isNearTimeout(job, now, 0)) items.push({ ...shared, id: `timeout:${job.id}`, kind: "timeout", deadlineAt: job.deadline_at });
  }
  // Two items without a deadline compare as NaN, which keeps their order.
  return items.sort((a, b) => time(a.deadlineAt) - time(b.deadlineAt) || 0);
}
