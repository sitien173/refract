import type { BoardSummary, CoordinatorProgress, OverviewActiveJob, Step } from "../api";
import { normalizePathCompare } from "./jobs";

export const NEAR_TIMEOUT_RATIO = 0.2;

const pad = (n: number) => String(n).padStart(2, "0");

/** Offset in milliseconds between the server clock (`serverNow`) and client clock at fetch time (`clientNowMs`). */
export function serverClockOffsetMs(serverNow: string, clientNowMs: number): number {
  const serverMs = Date.parse(serverNow);
  if (!Number.isFinite(serverMs) || !Number.isFinite(clientNowMs)) return 0;
  return serverMs - clientNowMs;
}

/** Milliseconds remaining until `deadlineAt`, adjusted by `clockOffsetMs`, or null when no deadline applies. */
export function timeLeftMs(deadlineAt: string | null | undefined, clientNowMs: number, clockOffsetMs: number): number | null {
  if (!deadlineAt) return null;
  const deadlineMs = Date.parse(deadlineAt);
  if (!Number.isFinite(deadlineMs) || !Number.isFinite(clientNowMs) || !Number.isFinite(clockOffsetMs)) return null;
  return Math.max(0, deadlineMs - (clientNowMs + clockOffsetMs));
}

/** Elapsed milliseconds since `startedAt`, adjusted by `clockOffsetMs`, or null when not started. */
export function elapsedMs(startedAt: string | null | undefined, clientNowMs: number, clockOffsetMs: number): number | null {
  if (!startedAt) return null;
  const startedMs = Date.parse(startedAt);
  if (!Number.isFinite(startedMs) || !Number.isFinite(clientNowMs) || !Number.isFinite(clockOffsetMs)) return null;
  return Math.max(0, clientNowMs + clockOffsetMs - startedMs);
}

/** True when time left is 20% of `timeout_s` or less; false when `timeout_s` is 0 or `deadline_at` is null. */
export function isNearTimeout(job: Pick<OverviewActiveJob, "timeout_s" | "deadline_at">, clientNowMs: number, clockOffsetMs: number): boolean {
  if (!Number.isFinite(job.timeout_s) || job.timeout_s <= 0 || !job.deadline_at) return false;
  const remaining = timeLeftMs(job.deadline_at, clientNowMs, clockOffsetMs);
  if (remaining === null) return false;
  // Exact integer arithmetic for 20% of timeout_s seconds in milliseconds: timeout_s * 1000 * 0.2 === timeout_s * 200.
  return remaining <= job.timeout_s * 200;
}

export function formatDurationCompact(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms)) return "-";
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  if (hours > 0) return `${hours}h ${pad(minutes)}m`;
  if (minutes > 0) return `${minutes}m ${pad(total % 60)}s`;
  return `${total}s`;
}

export function formatRelativeFromServer(iso: string, clientNowMs: number, clockOffsetMs: number): string {
  const timestamp = Date.parse(iso);
  if (!Number.isFinite(timestamp) || !Number.isFinite(clientNowMs) || !Number.isFinite(clockOffsetMs)) return iso;
  const serverNowMs = clientNowMs + clockOffsetMs;
  const diffInSeconds = Math.round((timestamp - serverNowMs) / 1000);
  const rtf = new Intl.RelativeTimeFormat("en");

  const absSeconds = Math.abs(diffInSeconds);
  if (absSeconds < 60) return rtf.format(diffInSeconds, "second");

  const diffInMinutes = Math.round(diffInSeconds / 60);
  if (Math.abs(diffInMinutes) < 60) return rtf.format(diffInMinutes, "minute");

  const diffInHours = Math.round(diffInMinutes / 60);
  if (Math.abs(diffInHours) < 24) return rtf.format(diffInHours, "hour");

  const diffInDays = Math.round(diffInHours / 24);
  if (Math.abs(diffInDays) < 30) return rtf.format(diffInDays, "day");

  const diffInMonths = Math.round(diffInDays / 30);
  if (Math.abs(diffInMonths) < 12) return rtf.format(diffInMonths, "month");

  return rtf.format(Math.round(diffInDays / 365), "year");
}

/** "closes in 8m 12s" for a question with `msLeft` until its deadline, "closing" at 0, or null without a deadline. */
export function closesInText(msLeft: number | null): string | null {
  if (msLeft === null || !Number.isFinite(msLeft)) return null;
  return msLeft <= 0 ? "closing" : `closes in ${formatDurationCompact(msLeft)}`;
}

/** The step a plan works on: the first `in_progress` step, else the first `failed` step, else the first `pending` step, else null. */
export function currentPlanStep(steps: readonly Step[]): Step | null {
  for (const status of ["in_progress", "failed", "pending"] as const) {
    const match = steps.find((step) => step.status === status);
    if (match) return match;
  }
  return null;
}

const isCompleted = (step: Step) => step.status === "done" || step.status === "skipped";

/**
 * The number of leading steps that are done or skipped. The run stops at the first other step and at a step for which `keepOpen`
 * returns true, such as a step that still shows running jobs.
 */
export function completedPrefixLength(steps: readonly Step[], keepOpen?: (index: number) => boolean): number {
  let count = 0;
  while (count < steps.length && isCompleted(steps[count]) && !keepOpen?.(count)) count += 1;
  return count;
}

/** "Step 1 done" or "Steps 1 to 6 done" for the first `count` steps, with "done or skipped" when one of them was skipped. */
export function completedRangeLabel(steps: readonly Step[], count: number): string {
  const verb = steps.slice(0, count).some((step) => step.status === "skipped") ? "done or skipped" : "done";
  return count === 1 ? `Step 1 ${verb}` : `Steps 1 to ${count} ${verb}`;
}

/** The Jobs console path filtered to the main repository of a plan, or the unfiltered console when the plan has no root. */
export function planConsolePath(snapshot: Pick<CoordinatorProgress, "repo_root" | "main_repo_root">): string {
  const root = snapshot.main_repo_root || snapshot.repo_root;
  return root ? `/dashboard/jobs?repo=${encodeURIComponent(root)}` : "/dashboard/jobs";
}

export const isBoardDone = (status: string) => status.toUpperCase() === "DONE";
export const isBoardBlocked = (status: string) => status.toUpperCase() === "BLOCKED";

/** The one board of the plan's repository that is not DONE, or null when none or several match. */
export function planBoard(boards: readonly BoardSummary[] | null | undefined, snapshot: Pick<CoordinatorProgress, "repo_root" | "main_repo_root">): BoardSummary | null {
  const roots = new Set([snapshot.repo_root, snapshot.main_repo_root].filter((root): root is string => Boolean(root)).map(normalizePathCompare));
  const matches = (boards ?? []).filter((board) => board.project && roots.has(normalizePathCompare(board.project)) && !isBoardDone(board.status));
  return matches.length === 1 ? matches[0] : null;
}

/** "Active" for "ACTIVE": a board status in sentence case. */
export function boardStatusLabel(status: string): string {
  const lower = status.toLowerCase();
  return lower ? lower[0].toUpperCase() + lower.slice(1) : "Unknown";
}
