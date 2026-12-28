/** The items of the command palette: the pages, boards, repositories, and loaded jobs that match a query. */
import type { BoardSummary, JobPage, JobSummary } from "../api";
import { boardPath, jobPath } from "../router";
import { openBoards } from "./board";
import { jobTitle, normalizePathCompare } from "./jobs";

export type PaletteItem = { id: string; label: string; href: string; group: "Pages" | "Boards" | "Repositories" | "Jobs" | "Search" };

const JOB_LIMIT = 8;
const REMOVED_GROUP = "Removed worktrees";

const PAGES: PaletteItem[] = [
  { id: "page-overview", label: "Overview", href: "/dashboard/", group: "Pages" },
  { id: "page-jobs", label: "Jobs", href: "/dashboard/jobs", group: "Pages" },
  { id: "page-boards", label: "Boards", href: "/dashboard/boards", group: "Pages" },
  { id: "page-memory", label: "Memory", href: "/dashboard/memory", group: "Pages" },
];

/** The entries with a text that contains the needle; those that start with it come first. */
function ranked<T>(entries: readonly T[], needle: string, texts: (entry: T) => (string | null | undefined)[]): T[] {
  const starts: T[] = [];
  const contains: T[] = [];
  for (const entry of entries) {
    const values = texts(entry).flatMap((value) => (value ? [value.toLowerCase()] : []));
    if (values.some((value) => value.startsWith(needle))) starts.push(entry);
    else if (values.some((value) => value.includes(needle))) contains.push(entry);
  }
  return [...starts, ...contains];
}

/** Each job of the cached job pages once, the latest update first. */
export function loadedJobs(pages: readonly JobPage[]): JobSummary[] {
  const byId = new Map(pages.flatMap((page) => page.jobs).map((job) => [job.id, job]));
  return [...byId.values()].sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? ""));
}

type Repository = { root: string; href: string };

/**
 * The distinct repositories of the boards and the loaded jobs. The `repo` filter accepts only a main repository root, and a board project can be a
 * worktree. A loaded job of the same project gives the main root. Without one, the item searches the jobs by the project path.
 */
function repositories(boards: readonly BoardSummary[], jobs: readonly JobSummary[]): Repository[] {
  const mainRoots = new Map<string, string>();
  for (const job of jobs) {
    const root = job.repo_root || job.project_root;
    if (!root || root === REMOVED_GROUP) continue;
    mainRoots.set(normalizePathCompare(root), root);
    if (job.project_root) mainRoots.set(normalizePathCompare(job.project_root), root);
  }
  const found = new Map<string, Repository>();
  const add = (root: string, key: "repo" | "q") => {
    const id = normalizePathCompare(root);
    if (!found.has(id)) found.set(id, { root, href: `/dashboard/jobs?${key}=${encodeURIComponent(root)}` });
  };
  for (const board of boards) {
    const main = mainRoots.get(normalizePathCompare(board.project));
    if (main) add(main, "repo");
    else if (board.project) add(board.project, "q");
  }
  for (const root of mainRoots.values()) add(root, "repo");
  return [...found.values()];
}

const boardItem = (board: BoardSummary): PaletteItem => ({ id: `board-${board.id}`, label: board.slug, href: boardPath(board.id), group: "Boards" });

/** An empty query lists the pages and the open boards. Any other query ends with the search of all jobs. */
export function paletteItems(query: string, boards: BoardSummary[], jobs: JobSummary[]): PaletteItem[] {
  const text = query.trim();
  if (!text) return [...PAGES, ...openBoards(boards).map(boardItem)];
  const needle = text.toLowerCase();
  return [
    ...ranked(PAGES, needle, (page) => [page.label]),
    ...ranked(boards, needle, (board) => [board.slug]).map(boardItem),
    ...ranked(repositories(boards, jobs), needle, ({ root }) => [root]).map(({ root, href }): PaletteItem => ({ id: `repo-${root}`, label: root, href, group: "Repositories" })),
    ...ranked(jobs, needle, (job) => [jobTitle(job).text, job.id, job.agent, job.session])
      .slice(0, JOB_LIMIT)
      .map((job): PaletteItem => ({ id: `job-${job.id}`, label: jobTitle(job).text, href: jobPath(job.id), group: "Jobs" })),
    {
      id: "search",
      label: `Search all jobs for "${text}" by ID, project, state, agent, target, or session`,
      href: `/dashboard/jobs?q=${encodeURIComponent(text)}`,
      group: "Search",
    },
  ];
}
