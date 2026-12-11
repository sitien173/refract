import { describe, expect, it, vi } from "vitest";
import { groupJobsByRepo, jobFailureKind, jobLabel, jobStateTone, normalizePathCompare, REMOVED_WORKTREES_GROUP, stateBadgeClass, stateDotClass } from "./jobs";

describe("jobs logic", () => {
  describe("jobLabel", () => {
    const fixedNow = new Date("2026-11-08T12:00:00Z").getTime();

    it("formats full job label with agent, session, target, reasoning, relative time, and short id", () => {
      const label = jobLabel(
        {
          id: "1234567890abcdef",
          agent: "consult",
          session: "s1",
          target: "local",
          effective_reasoning: "high",
          updated_at: "2026-11-08T11:55:00Z",
          created_at: "2026-11-08T11:00:00Z",
        },
        fixedNow,
      );
      expect(label.title).toBe("consult · s1");
      expect(label.meta).toBe("local · high · 5 minutes ago · 12345678");
    });

    it("omits session when session is null or empty", () => {
      const withNullSession = jobLabel({
        id: "12345678",
        agent: "plan",
        session: null,
        target: "local",
      });
      expect(withNullSession.title).toBe("plan");

      const withEmptySession = jobLabel({
        id: "12345678",
        agent: "plan",
        session: "",
        target: "local",
      });
      expect(withEmptySession.title).toBe("plan");
    });

    it("falls back to 'job' when agent is null or empty", () => {
      const nullWfWithSession = jobLabel({
        id: "12345678",
        agent: null,
        session: "s1",
        target: null,
      });
      expect(nullWfWithSession.title).toBe("job · s1");

      const nullWfNoSession = jobLabel({
        id: "12345678",
        agent: null,
        session: null,
        target: null,
      });
      expect(nullWfNoSession.title).toBe("job");

      const emptyWfNoSession = jobLabel({
        id: "12345678",
        agent: "",
        session: "",
        target: null,
      });
      expect(emptyWfNoSession.title).toBe("job");
    });

    it("defaults empty or missing effective_reasoning to default and skips missing target/time/id", () => {
      const onlyId = jobLabel({
        id: "1234567890",
        agent: "run",
        target: null,
      });
      expect(onlyId.meta).toBe("default · 12345678");

      const onlyTime = jobLabel(
        {
          id: "",
          agent: "run",
          target: null,
          effective_reasoning: "",
          updated_at: "2026-11-08T11:55:00Z",
        },
        fixedNow,
      );
      expect(onlyTime.meta).toBe("default · 5 minutes ago");

      const allMissing = jobLabel({
        id: "",
        agent: null,
        target: null,
        effective_reasoning: null,
      });
      expect(allMissing.meta).toBe("default");
    });

    it("formats relative time using system timers when now is not provided", () => {
      vi.useFakeTimers();
      try {
        vi.setSystemTime(new Date("2026-11-08T12:00:00Z"));
        const label = jobLabel({
          id: "12345678",
          agent: "consult",
          target: null,
          updated_at: "2026-11-08T11:55:00Z",
        });
        expect(label.meta).toBe("default · 5 minutes ago · 12345678");
      } finally {
        vi.useRealTimers();
      }
    });

    it("skips relative time part when updated_at is an invalid date string", () => {
      const label = jobLabel({
        id: "12345678",
        agent: "consult",
        target: "local",
        effective_reasoning: "medium",
        updated_at: "invalid-date",
      });
      expect(label.meta).toBe("local · medium · 12345678");
    });
  });

  describe("groupJobsByRepo", () => {
    it("groups a repo and its linked worktrees with main first, active by newest job, removed last, and repo groups by newest job", () => {
      const items = [
        { id: "b1", project_root: "/work/beta", repo_root: "/work/beta", branch: "main", removed: false, created_at: "2026-12-08T10:10:00Z" },
        { id: "a-gone", project_root: "/work/alpha/.claude/worktrees/old", repo_root: "/work/alpha", branch: "", removed: true, created_at: "2026-12-08T10:09:00Z" },
        { id: "a-feat-new", project_root: "/work/alpha/.claude/worktrees/feat", repo_root: "/work/alpha", branch: "feat/ui", removed: false, created_at: "2026-12-08T10:08:00Z" },
        { id: "a-fix", project_root: "/work/alpha/.claude/worktrees/fix", repo_root: "/work/alpha", branch: "fix/bug", removed: false, created_at: "2026-12-08T10:05:00Z" },
        { id: "a-main", project_root: "/work/alpha", repo_root: "/work/alpha", branch: "main", removed: false, created_at: "2026-12-08T10:01:00Z" },
        { id: "a-feat-old", project_root: "/work/alpha/.claude/worktrees/feat", repo_root: "/work/alpha", branch: "feat/ui", removed: false, created_at: "2026-12-08T10:00:00Z" },
        { id: "orphan", project_root: "/gone/orphan", repo_root: REMOVED_WORKTREES_GROUP, branch: "", removed: true, created_at: "2026-12-08T10:12:00Z" },
      ];

      const groups = groupJobsByRepo(items);
      expect(groups.map((g) => ({ root: g.root, name: g.name, total: g.total, isRemovedSentinel: g.isRemovedSentinel }))).toEqual([
        { root: "/work/beta", name: "beta", total: 1, isRemovedSentinel: false },
        { root: "/work/alpha", name: "alpha", total: 5, isRemovedSentinel: false },
        { root: REMOVED_WORKTREES_GROUP, name: REMOVED_WORKTREES_GROUP, total: 1, isRemovedSentinel: true },
      ]);

      const alpha = groups[1];
      expect(alpha.worktrees.map((w) => ({ label: w.label, isMain: w.isMain, removed: w.removed, ids: w.items.map((i) => i.id) }))).toEqual([
        { label: "main", isMain: true, removed: false, ids: ["a-main"] },
        { label: "feat/ui", isMain: false, removed: false, ids: ["a-feat-new", "a-feat-old"] },
        { label: "fix/bug", isMain: false, removed: false, ids: ["a-fix"] },
        { label: "old", isMain: false, removed: true, ids: ["a-gone"] },
      ]);

      expect(groups[2].worktrees[0]).toMatchObject({ label: "orphan", removed: true });
    });

    it("falls back to project_root when repo_root is nullish, groups empty roots under No project, and extracts Windows folder names", () => {
      const items = [
        { id: "1", project_root: null, repo_root: null, branch: null, removed: null, created_at: "2026-12-08T10:03:00Z" },
        { id: "2", project_root: "C:\\work\\repo", repo_root: undefined, branch: "", removed: null, created_at: "2026-12-08T10:02:00Z" },
        { id: "3", project_root: "", repo_root: null, branch: null, removed: null, created_at: "2026-12-08T10:01:00Z" },
      ];
      const groups = groupJobsByRepo(items);
      expect(groups.map((g) => ({ root: g.root, name: g.name, total: g.total }))).toEqual([
        { root: "", name: "No project", total: 2 },
        { root: "C:\\work\\repo", name: "repo", total: 1 },
      ]);
      expect(groups[1].worktrees[0].label).toBe("repo");
      expect(groupJobsByRepo([])).toEqual([]);
    });

    it("stays stable across Load more jobs without reordering existing groups or rows", () => {
      const page1 = [
        { id: "j4", project_root: "/work/a", repo_root: "/work/a", branch: "main", removed: false, created_at: "2026-12-08T10:04:00Z" },
        { id: "j3", project_root: "/work/b", repo_root: "/work/b", branch: "main", removed: false, created_at: "2026-12-08T10:03:00Z" },
      ];
      const page2 = [
        { id: "j2", project_root: "/work/a", repo_root: "/work/a", branch: "main", removed: false, created_at: "2026-12-08T10:02:00Z" },
        { id: "j1", project_root: "/work/c", repo_root: "/work/c", branch: "main", removed: false, created_at: "2026-12-08T10:01:00Z" },
      ];
      const first = groupJobsByRepo(page1);
      const combined = groupJobsByRepo([...page1, ...page2]);
      expect(first.map((g) => g.root)).toEqual(["/work/a", "/work/b"]);
      expect(combined.map((g) => g.root)).toEqual(["/work/a", "/work/b", "/work/c"]);
      expect(combined[0].worktrees[0].items.map((j) => j.id)).toEqual(["j4", "j2"]);
    });
  });

  describe("normalizePathCompare", () => {
    it("converts backslashes to slashes and drops trailing slashes but keeps a lone root", () => {
      expect(normalizePathCompare("C:\\work\\alpha\\")).toBe("C:/work/alpha");
      expect(normalizePathCompare("/work/alpha///")).toBe("/work/alpha");
      expect(normalizePathCompare("/")).toBe("/");
    });
  });

  describe("jobStateTone", () => {
    it("maps each job state to its theme color tone", () => {
      expect(jobStateTone("succeeded")).toBe("success");
      expect(jobStateTone("failed")).toBe("destructive");
      expect(jobStateTone("queued")).toBe("warning");
      expect(jobStateTone("interrupted")).toBe("warning");
      expect(jobStateTone("running")).toBe("primary");
      expect(jobStateTone("cancelled")).toBe("muted");
      expect(jobStateTone("unknown")).toBe("muted");
    });
  });

  describe("stateDotClass and stateBadgeClass", () => {
    it("returns themed dot classes for every tone", () => {
      expect(stateDotClass("success")).toBe("bg-success");
      expect(stateDotClass("destructive")).toBe("bg-destructive");
      expect(stateDotClass("warning")).toBe("bg-warning");
      expect(stateDotClass("primary")).toBe("bg-primary");
      expect(stateDotClass("muted")).toBe("bg-muted-foreground");
    });

    it("returns unselected badge classes by default and card-contrast badge classes when selected", () => {
      expect(stateBadgeClass("success")).toBe("bg-success/12 text-success");
      expect(stateBadgeClass("destructive")).toBe("bg-error-surface text-destructive");
      expect(stateBadgeClass("warning")).toBe("bg-warning-surface text-warning");
      expect(stateBadgeClass("primary")).toBe("bg-primary/12 text-primary");
      expect(stateBadgeClass("muted")).toBe("bg-muted text-muted-foreground");
      expect(stateBadgeClass("primary", false)).toBe("bg-primary/12 text-primary");

      expect(stateBadgeClass("success", true)).toBe("bg-card text-success");
      expect(stateBadgeClass("destructive", true)).toBe("bg-card text-destructive");
      expect(stateBadgeClass("warning", true)).toBe("bg-card text-warning");
      expect(stateBadgeClass("primary", true)).toBe("bg-card text-primary");
      expect(stateBadgeClass("muted", true)).toBe("bg-card/90 text-muted-foreground");
    });
  });

  describe("jobFailureKind", () => {
    it("returns failure_kind only for failed jobs with a non-empty failure_kind", () => {
      expect(jobFailureKind({ state: "failed", failure_kind: "timeout" })).toBe("timeout");
      expect(jobFailureKind({ state: "failed", failure_kind: null })).toBeNull();
      expect(jobFailureKind({ state: "failed", failure_kind: "" })).toBeNull();
      expect(jobFailureKind({ state: "succeeded", failure_kind: "timeout" })).toBeNull();
      expect(jobFailureKind({ state: "cancelled", failure_kind: "cancelled" })).toBeNull();
    });
  });
});
