import { describe, expect, it } from "vitest";
import type { BoardSummary, JobSummary } from "../api";
import { paletteItems } from "./palette";

const board = (id: string, slug: string, project = "/work/api", status = "ACTIVE"): BoardSummary => ({
  id,
  project,
  slug,
  status,
  current_phase: 1,
  updated_at: "2026-12-08T09:00:00Z",
});
const job = (id: string, title: string, extra: Partial<JobSummary> = {}) =>
  ({ id, title, agent: "worker", session: null, project_root: "/work/api", updated_at: "2026-12-08T09:00:00Z", ...extra }) as JobSummary;
const boards = [board("b1", "parser"), board("b2", "swarm", "/work/web", "DONE")];
const labels = (query: string, jobs: JobSummary[] = []) => paletteItems(query, boards, jobs).map((item) => `${item.group}:${item.label}`);

describe("paletteItems", () => {
  it("lists the four pages and the open boards for an empty query, without a search item", () => {
    expect(labels("  ", [job("j1", "Fix it")])).toEqual(["Pages:Overview", "Pages:Jobs", "Pages:Boards", "Pages:Memory", "Boards:parser"]);
  });

  it("finds a board, including a done one, and ends with the search item", () => {
    expect(labels("swar")).toEqual(["Boards:swarm", 'Search:Search all jobs for "swar" by ID, project, state, agent, target, or session']);
    expect(paletteItems("swar", boards, [])[0].href).toBe("/dashboard/boards/b2");
  });

  it("offers only the search item when nothing local matches, with the query encoded", () => {
    expect(paletteItems(" a&b #1 ", boards, [])).toEqual([
      { id: "search", label: 'Search all jobs for "a&b #1" by ID, project, state, agent, target, or session', href: "/dashboard/jobs?q=a%26b%20%231", group: "Search" },
    ]);
  });

  it("lists each repository of the boards and jobs once, with the repository filter", () => {
    const jobs = [
      job("j1", "One", { project_root: "/work/cli/wt", repo_root: "/work/cli" }),
      job("j2", "Two", { project_root: "C:\\work\\cli" }),
      job("j3", "Three", { repo_root: "/work/api" }),
    ];
    const repos = paletteItems("work", boards, jobs).filter((item) => item.group === "Repositories");
    expect(repos.map((item) => item.label)).toEqual(["/work/api", "/work/web", "/work/cli", "C:\\work\\cli"]);
    expect(repos[2].href).toBe("/dashboard/jobs?repo=%2Fwork%2Fcli");
  });

  it("resolves a board in a worktree to its main repository, else searches by the project path", () => {
    const worktree = board("b3", "shell", "C:\\work\\cli\\wt");
    const known = job("j1", "One", { project_root: "C:/work/cli/wt", repo_root: "C:/work/cli" });
    const repos = (jobs: JobSummary[]) => paletteItems("cli", [worktree], jobs).filter((item) => item.group === "Repositories");
    expect(repos([known]).map((item) => item.href)).toEqual(["/dashboard/jobs?repo=C%3A%2Fwork%2Fcli"]);
    expect(repos([]).map((item) => item.href)).toEqual(["/dashboard/jobs?q=C%3A%5Cwork%5Ccli%5Cwt"]);
  });

  it("limits job matches to 8, ranks a title that starts with the query first, and links each job", () => {
    const jobs = [job("x0", "Old parser"), ...Array.from({ length: 9 }, (_, i) => job(`j${i}`, `parser step ${i}`))];
    const found = paletteItems("parser", [], jobs).filter((item) => item.group === "Jobs");
    expect(found).toHaveLength(8);
    expect(found[0]).toMatchObject({ label: "parser step 0", href: "/dashboard/jobs/j0" });
  });

  it("matches a job by ID and a page by name", () => {
    expect(labels("abc123", [job("abc12345", "Fix it")])[0]).toBe("Jobs:Fix it");
    expect(labels("over")[0]).toBe("Pages:Overview");
  });
});
