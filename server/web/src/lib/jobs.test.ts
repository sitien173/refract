import { describe, expect, it, vi } from "vitest";
import {
  groupJobsByRepo,
  jobFailureKind,
  jobLabel,
  jobStateTone,
  jobTitle,
  normalizePathCompare,
  REMOVED_WORKTREES_GROUP,
  retryLabel,
  stateBadgeClass,
  stateDotClass,
  titleSuffixes,
} from "./jobs";

describe("jobs logic", () => {
  describe("jobLabel", () => {
    const fixedNow = new Date("2026-11-08T12:00:00Z").getTime();

    it("uses the server title and keeps agent, target, reasoning, relative time, session, and short id as meta", () => {
      const label = jobLabel(
        {
          id: "1234567890abcdef",
          title: "plan-x · Phase 2: Add the parser",
          agent: "consult",
          session: "s1",
          target: "local",
          effective_reasoning: "high",
          updated_at: "2026-11-08T11:55:00Z",
          created_at: "2026-11-08T11:00:00Z",
        },
        fixedNow,
      );
      expect(label.title).toBe("plan-x · Phase 2: Add the parser");
      expect(label.meta).toBe("consult · local · high · 5 minutes ago · session s1 · 12345678");
    });

    it("falls back to the agent and short id when the title is missing or blank, and moves the session to meta", () => {
      const label = jobLabel(
        {
          id: "1234567890abcdef",
          agent: "consult",
          session: "s1",
          target: "local",
          effective_reasoning: "high",
          updated_at: "2026-11-08T11:55:00Z",
        },
        fixedNow,
      );
      expect(label.title).toBe("consult · 12345678");
      expect(label.meta).toBe("local · high · 5 minutes ago · session s1");
      expect(jobLabel({ id: "12345678", title: "  ", agent: "plan", session: null, target: "local" }).title).toBe("plan · 12345678");
      expect(jobLabel({ id: "12345678", title: null, agent: "plan", session: "", target: "local" }).meta).toBe("local · default");
    });

    it("falls back to Job and the short id when agent is null or empty", () => {
      expect(jobLabel({ id: "1234567890", agent: null, session: "s1", target: null }).title).toBe("Job 12345678");
      expect(jobLabel({ id: "12345678", agent: "", session: "", target: null }).title).toBe("Job 12345678");
      expect(jobTitle({ id: "", agent: null }).text).toBe("Job");
    });

    it("defaults empty or missing effective_reasoning to default and skips missing target, time, and id", () => {
      const onlyId = jobLabel({ id: "1234567890", title: "Fix it", agent: null, target: null });
      expect(onlyId.meta).toBe("default · 12345678");

      const onlyTime = jobLabel({ id: "", title: "Fix it", agent: null, target: null, effective_reasoning: "", updated_at: "2026-11-08T11:55:00Z" }, fixedNow);
      expect(onlyTime.meta).toBe("default · 5 minutes ago");

      const allMissing = jobLabel({ id: "", agent: null, target: null, effective_reasoning: null });
      expect(allMissing.meta).toBe("default");
    });

    it("formats relative time using system timers when now is not provided", () => {
      vi.useFakeTimers();
      try {
        vi.setSystemTime(new Date("2026-11-08T12:00:00Z"));
        const label = jobLabel({ id: "12345678", title: "Fix it", agent: "consult", target: null, updated_at: "2026-11-08T11:55:00Z" });
        expect(label.meta).toBe("consult · default · 5 minutes ago · 12345678");
      } finally {
        vi.useRealTimers();
      }
    });

    it("skips relative time part when updated_at is an invalid date string", () => {
      const label = jobLabel({ id: "12345678", title: "Fix it", agent: "consult", target: "local", effective_reasoning: "medium", updated_at: "invalid-date" });
      expect(label.meta).toBe("consult · local · medium · 12345678");
    });

    it("appends a distinguishing suffix to the title and does not repeat it in meta", () => {
      const job = { id: "1234567890", title: "Fix it", agent: "consult", session: "s1", target: null };
      expect(jobLabel(job, undefined, "session s1")).toEqual({ title: "Fix it · session s1", meta: "consult · default · 12345678" });
      expect(jobLabel(job, undefined, "12345678")).toEqual({ title: "Fix it · 12345678", meta: "consult · default · session s1" });
    });
  });

  describe("titleSuffixes", () => {
    const job = (id: string, title: string | null, session: string | null = null, agent: string | null = "consult") => ({ id, title, session, agent, target: null });

    it("gives no suffix to titles that only one loaded job has", () => {
      expect(titleSuffixes([job("a1", "One"), job("b2", "Two"), job("c3", null)]).size).toBe(0);
    });

    it("tells shared titles apart by a unique session, else by the short id", () => {
      const suffixes = titleSuffixes([
        job("aaaaaaaa-1", "Review", "s1"),
        job("bbbbbbbb-2", "Review", "s2"),
        job("cccccccc-3", "Fix", "same"),
        job("dddddddd-4", "Fix", "same"),
        job("eeeeeeee-5", "Fix", null),
      ]);
      expect(suffixes.get("aaaaaaaa-1")).toBe("session s1");
      expect(suffixes.get("bbbbbbbb-2")).toBe("session s2");
      expect(suffixes.get("cccccccc-3")).toBe("cccccccc");
      expect(suffixes.get("dddddddd-4")).toBe("dddddddd");
      expect(suffixes.get("eeeeeeee-5")).toBe("eeeeeeee");
    });
  });

  describe("retryLabel", () => {
    it("says Run again for a succeeded job and Retry for other terminal jobs", () => {
      expect(retryLabel("succeeded")).toBe("Run again");
      for (const state of ["failed", "cancelled", "interrupted"]) expect(retryLabel(state)).toBe("Retry");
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
