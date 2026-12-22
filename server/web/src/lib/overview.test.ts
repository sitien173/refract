import { describe, expect, it } from "vitest";
import type { BoardSummary } from "../api";
import {
  boardStatusCounts,
  boardStatusLabel,
  closesInText,
  completedPrefixLength,
  completedRangeLabel,
  currentPlanStep,
  elapsedMs,
  formatDurationCompact,
  formatRelativeFromServer,
  groupAttention,
  isNearTimeout,
  planBoard,
  planConsolePath,
  serverClockOffsetMs,
  timeLeftMs,
} from "./overview";

describe("overview clock and timeout helpers", () => {
  it("computes server clock offset as server now minus client time at fetch", () => {
    const serverNow = "2026-12-08T10:00:00Z";
    const client5MinAhead = Date.parse("2026-12-08T10:05:00Z");
    const client2MinBehind = Date.parse("2026-12-08T09:58:00Z");

    expect(serverClockOffsetMs(serverNow, client5MinAhead)).toBe(-300_000);
    expect(serverClockOffsetMs(serverNow, client2MinBehind)).toBe(120_000);
    expect(serverClockOffsetMs("not-a-date", client5MinAhead)).toBe(0);
  });

  it("computes time left using the server clock offset when client clock is 5 minutes ahead", () => {
    const serverNow = "2026-12-08T10:00:00Z";
    const clientAtFetch = Date.parse("2026-12-08T10:05:00Z");
    const offset = serverClockOffsetMs(serverNow, clientAtFetch);
    // Deadline is 180 s after server now (which is 120 s BEFORE clientAtFetch).
    const deadlineAt = "2026-12-08T10:03:00Z";

    expect(timeLeftMs(deadlineAt, clientAtFetch, offset)).toBe(180_000);
    // 30 s later on client clock -> 150 s left on server.
    expect(timeLeftMs(deadlineAt, clientAtFetch + 30_000, offset)).toBe(150_000);
    // Past deadline clamps to 0.
    expect(timeLeftMs(deadlineAt, clientAtFetch + 200_000, offset)).toBe(0);
    expect(timeLeftMs(null, clientAtFetch, offset)).toBeNull();
    expect(timeLeftMs("bad", clientAtFetch, offset)).toBeNull();
  });

  it("flags near-timeout at or below the 20% boundary, and returns false for timeout_s 0, null deadline, or skewed clock above 20%", () => {
    const serverNow = "2026-12-08T10:00:00Z";
    const client5MinAhead = Date.parse("2026-12-08T10:05:00Z");
    const offset = serverClockOffsetMs(serverNow, client5MinAhead);

    // timeout_s = 300 -> 20% boundary is 60_000 ms.
    expect(isNearTimeout({ timeout_s: 300, deadline_at: "2026-12-08T10:01:00.000Z" }, client5MinAhead, offset)).toBe(true);
    expect(isNearTimeout({ timeout_s: 300, deadline_at: "2026-12-08T10:01:00.001Z" }, client5MinAhead, offset)).toBe(false);
    expect(isNearTimeout({ timeout_s: 300, deadline_at: "2026-12-08T10:00:30.000Z" }, client5MinAhead, offset)).toBe(true);

    // With client 5 minutes ahead, a 600 s job with 180 s left (30%) would look overdue without the offset,
    // but must NOT be flagged near timeout when the server offset is applied.
    expect(isNearTimeout({ timeout_s: 600, deadline_at: "2026-12-08T10:03:00Z" }, client5MinAhead, offset)).toBe(false);
    // At 120 s left (exact 20% of 600 s), it IS near timeout.
    expect(isNearTimeout({ timeout_s: 600, deadline_at: "2026-12-08T10:02:00Z" }, client5MinAhead, offset)).toBe(true);

    // timeout_s === 0 or deadline_at === null must always be false.
    expect(isNearTimeout({ timeout_s: 0, deadline_at: "2026-12-08T10:00:05Z" }, client5MinAhead, offset)).toBe(false);
    expect(isNearTimeout({ timeout_s: 300, deadline_at: null }, client5MinAhead, offset)).toBe(false);
  });

  it("computes elapsed time using the server clock offset and formats compact durations", () => {
    const serverNow = "2026-12-08T10:00:00Z";
    const client5MinAhead = Date.parse("2026-12-08T10:05:00Z");
    const offset = serverClockOffsetMs(serverNow, client5MinAhead);

    expect(elapsedMs("2026-12-08T09:58:45Z", client5MinAhead, offset)).toBe(75_000);
    expect(elapsedMs(null, client5MinAhead, offset)).toBeNull();

    expect(formatDurationCompact(null)).toBe("-");
    expect(formatDurationCompact(0)).toBe("0s");
    expect(formatDurationCompact(45_900)).toBe("45s");
    expect(formatDurationCompact(75_000)).toBe("1m 15s");
    expect(formatDurationCompact(3_900_000)).toBe("1h 05m");
  });

  it("formats relative timestamps using the server-adjusted clock", () => {
    const serverNow = "2026-12-08T10:00:00Z";
    const client5MinAhead = Date.parse("2026-12-08T10:05:00Z");
    const offset = serverClockOffsetMs(serverNow, client5MinAhead);

    expect(formatRelativeFromServer("2026-12-08T09:55:00Z", client5MinAhead, offset)).toBe("5 minutes ago");
    expect(formatRelativeFromServer("2026-12-08T08:00:00Z", client5MinAhead, offset)).toBe("2 hours ago");
  });
});

describe("closesInText", () => {
  it("formats the time left, says closing at 0, and returns null without a deadline", () => {
    expect(closesInText(492_000)).toBe("closes in 8m 12s");
    expect(closesInText(0)).toBe("closing");
    expect(closesInText(null)).toBeNull();
  });
});

describe("groupAttention", () => {
  type Item = { id: string; path?: string | null; nest?: boolean };
  const group = (items: Item[]) => groupAttention(items, (item) => ({ path: item.path, nest: item.nest })).map((g) => ({ root: g.root, ids: g.items.map((item) => item.id) }));

  it("groups by path in the order of the first item and puts items without a path last", () => {
    expect(group([{ id: "a", path: "/work/api" }, { id: "none" }, { id: "b", path: "/work/web" }, { id: "c", path: "/work/api/" }])).toEqual([
      { root: "/work/api", ids: ["a", "c"] },
      { root: "/work/web", ids: ["b"] },
      { root: null, ids: ["none"] },
    ]);
  });

  it("treats backslash and slash paths as one project", () => {
    expect(
      group([
        { id: "a", path: "C:\\work\\api" },
        { id: "b", path: "C:/work/api" },
      ]),
    ).toEqual([{ root: "C:\\work\\api", ids: ["a", "b"] }]);
  });

  it("puts a nested item in the deepest project that holds its path, and in its own group otherwise", () => {
    expect(
      group([
        { id: "session-sub", path: "/work/api/pkg/core", nest: true },
        { id: "session-alone", path: "/work/docs", nest: true },
        { id: "session-sibling", path: "/work/api-old", nest: true },
        { id: "job", path: "/work/api" },
        { id: "job-pkg", path: "/work/api/pkg" },
      ]),
    ).toEqual([
      { root: "/work/api/pkg", ids: ["session-sub", "job-pkg"] },
      { root: "/work/docs", ids: ["session-alone"] },
      { root: "/work/api-old", ids: ["session-sibling"] },
      { root: "/work/api", ids: ["job"] },
    ]);
  });
});

describe("plan and board helpers", () => {
  const board = (id: string, project: string, status: string): BoardSummary => ({ id, project, slug: id, status, current_phase: null, updated_at: "2026-12-08T10:00:00Z" });

  it("picks the current plan step as the first in_progress, else failed, else pending step", () => {
    expect(
      currentPlanStep([
        { title: "A", status: "done" },
        { title: "B", status: "failed" },
        { title: "C", status: "in_progress" },
      ])?.title,
    ).toBe("C");
    expect(
      currentPlanStep([
        { title: "A", status: "pending" },
        { title: "B", status: "failed" },
      ])?.title,
    ).toBe("B");
    expect(
      currentPlanStep([
        { title: "A", status: "done" },
        { title: "B", status: "pending" },
      ])?.title,
    ).toBe("B");
    expect(currentPlanStep([{ title: "A", status: "done" }])).toBeNull();
  });

  it("counts the leading done or skipped steps and stops at a step to keep open", () => {
    const steps = [
      { title: "A", status: "done" },
      { title: "B", status: "skipped" },
      { title: "C", status: "in_progress" },
      { title: "D", status: "done" },
    ] as const;
    expect(completedPrefixLength(steps)).toBe(2);
    expect(completedPrefixLength(steps, (index) => index === 1)).toBe(1);
    expect(completedPrefixLength([])).toBe(0);
    expect(completedPrefixLength([{ title: "A", status: "failed" }])).toBe(0);
  });

  it("labels a folded range of steps", () => {
    const done = [
      { title: "A", status: "done" },
      { title: "B", status: "done" },
    ] as const;
    expect(completedRangeLabel(done, 1)).toBe("Step 1 done");
    expect(completedRangeLabel(done, 2)).toBe("Steps 1 to 2 done");
    expect(completedRangeLabel([{ title: "A", status: "skipped" }], 1)).toBe("Step 1 done or skipped");
  });

  it("links the console to the plan's main repository, else its root, else the unfiltered console", () => {
    expect(planConsolePath({ repo_root: "/work/a/.worktrees/x", main_repo_root: "/work/a" })).toBe("/dashboard/jobs?repo=%2Fwork%2Fa");
    expect(planConsolePath({ repo_root: "C:\\work\\a", main_repo_root: null })).toBe("/dashboard/jobs?repo=C%3A%5Cwork%5Ca");
    expect(planConsolePath({ repo_root: "", main_repo_root: null })).toBe("/dashboard/jobs");
  });

  it("finds the plan's board only when exactly one board that is not DONE matches its root", () => {
    const plan = { repo_root: "C:\\work\\a\\", main_repo_root: null };
    expect(planBoard([board("b1", "C:/work/a", "ACTIVE"), board("b2", "C:/work/b", "ACTIVE")], plan)?.id).toBe("b1");
    expect(planBoard([board("b1", "C:/work/a", "active"), board("b2", "C:/work/a", "DONE")], plan)?.id).toBe("b1");
    expect(planBoard([board("b1", "C:/work/a", "ACTIVE"), board("b2", "C:/work/a", "BLOCKED")], plan)).toBeNull();
    expect(planBoard([board("b1", "C:/work/a", "DONE")], plan)).toBeNull();
    expect(planBoard([board("b1", "/work/main", "ACTIVE")], { repo_root: "/work/main/.worktrees/p1", main_repo_root: "/work/main" })?.id).toBe("b1");
    expect(planBoard(null, plan)).toBeNull();
    expect(planBoard([board("b1", "", "ACTIVE")], { repo_root: "", main_repo_root: null })).toBeNull();
  });

  it("counts boards by status in ACTIVE, BLOCKED, DONE order, then other statuses, ignoring case", () => {
    expect(boardStatusCounts([board("a", "/p", "done"), board("b", "/p", "BLOCKED"), board("c", "/p", "ACTIVE"), board("d", "/p", "active"), board("e", "/p", "PAUSED")])).toEqual([
      { status: "ACTIVE", count: 2 },
      { status: "BLOCKED", count: 1 },
      { status: "DONE", count: 1 },
      { status: "PAUSED", count: 1 },
    ]);
    expect(boardStatusCounts([])).toEqual([]);
  });

  it("labels a board status in sentence case and an empty status as Unknown", () => {
    expect(boardStatusLabel("BLOCKED")).toBe("Blocked");
    expect(boardStatusLabel("active")).toBe("Active");
    expect(boardStatusLabel("")).toBe("Unknown");
  });
});
