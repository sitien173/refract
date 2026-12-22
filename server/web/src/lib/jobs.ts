function getProjectName(projectRoot: string): string {
  const segments = projectRoot.split(/[/\\]/).filter(Boolean);
  return segments.pop() ?? projectRoot;
}

function formatRelativeTime(dateString: string, now: number = Date.now()): string {
  const timestamp = new Date(dateString).getTime();
  const diffInSeconds = Math.round((timestamp - now) / 1000);
  const rtf = new Intl.RelativeTimeFormat("en");

  const absSeconds = Math.abs(diffInSeconds);
  if (absSeconds < 60) {
    return rtf.format(diffInSeconds, "second");
  }

  const diffInMinutes = Math.round(diffInSeconds / 60);
  const absMinutes = Math.abs(diffInMinutes);
  if (absMinutes < 60) {
    return rtf.format(diffInMinutes, "minute");
  }

  const diffInHours = Math.round(diffInMinutes / 60);
  const absHours = Math.abs(diffInHours);
  if (absHours < 24) {
    return rtf.format(diffInHours, "hour");
  }

  const diffInDays = Math.round(diffInHours / 24);
  const absDays = Math.abs(diffInDays);
  if (absDays < 30) {
    return rtf.format(diffInDays, "day");
  }

  const diffInMonths = Math.round(diffInDays / 30);
  const absMonths = Math.abs(diffInMonths);
  if (absMonths < 12) {
    return rtf.format(diffInMonths, "month");
  }

  const diffInYears = Math.round(diffInDays / 365);
  return rtf.format(diffInYears, "year");
}

export type JobLike = {
  id: string;
  /** Server label: "<board> · Phase <N>: <title>" for a board job, else the first prompt line. */
  title?: string | null;
  agent: string | null;
  session?: string | null;
  target: string | null;
  effective_reasoning?: string | null;
  updated_at?: string;
  created_at?: string;
};

export function formatReasoning(reasoning: string | null | undefined): string {
  const trimmed = reasoning?.trim();
  return trimmed ? trimmed : "default";
}

export type JobLabelResult = {
  title: string;
  meta: string;
};

export type JobStateTone = "success" | "destructive" | "warning" | "primary" | "muted";

export function jobStateTone(state: string): JobStateTone {
  switch (state) {
    case "succeeded":
      return "success";
    case "failed":
      return "destructive";
    case "queued":
    case "interrupted":
      return "warning";
    case "running":
      return "primary";
    default:
      return "muted";
  }
}

export function stateDotClass(tone: JobStateTone): string {
  switch (tone) {
    case "success":
      return "bg-success";
    case "destructive":
      return "bg-destructive";
    case "warning":
      return "bg-warning";
    case "primary":
      return "bg-primary";
    case "muted":
      return "bg-muted-foreground";
  }
}

export function stateBadgeClass(tone: JobStateTone, selected = false): string {
  if (selected) {
    switch (tone) {
      case "success":
        return "bg-card text-success";
      case "destructive":
        return "bg-card text-destructive";
      case "warning":
        return "bg-card text-warning";
      case "primary":
        return "bg-card text-primary";
      case "muted":
        return "bg-card/90 text-muted-foreground";
    }
  }
  switch (tone) {
    case "success":
      return "bg-success/12 text-success";
    case "destructive":
      return "bg-error-surface text-destructive";
    case "warning":
      return "bg-warning-surface text-warning";
    case "primary":
      return "bg-primary/12 text-primary";
    case "muted":
      return "bg-muted text-muted-foreground";
  }
}

/** "Run again" repeats a job that succeeded; "Retry" repeats one that failed, was cancelled, or was interrupted. */
export function retryLabel(state: string | null | undefined): string {
  return state === "succeeded" ? "Run again" : "Retry";
}

export function jobFailureKind(job: { state: string; failure_kind?: string | null }): string | null {
  return job.state === "failed" && job.failure_kind ? job.failure_kind : null;
}

export const shortJobId = (id: string) => id.slice(0, 8);

/** The first 8 characters with an ellipsis when the ID is longer, for a job or worker session ID. */
export const abbreviateId = (id: string) => (id.length > 8 ? `${id.slice(0, 8)}…` : id);

export type JobTitle = {
  text: string;
  /** True when the server sent no title and the text is built from the agent and the short ID. */
  fallback: boolean;
};

/** The server title, else the agent and the short ID, else "Job" and the short ID. */
export function jobTitle(job: Pick<JobLike, "id" | "agent" | "title">): JobTitle {
  const title = job.title?.trim();
  if (title) return { text: title, fallback: false };
  const agent = job.agent?.trim();
  if (!job.id) return { text: agent || "Job", fallback: true };
  return { text: agent ? `${agent} · ${shortJobId(job.id)}` : `Job ${shortJobId(job.id)}`, fallback: true };
}

/**
 * A suffix for each loaded job whose title another loaded job shares: the session when no
 * other job with that title has the same session, else the short ID. Unique titles get none.
 */
export function titleSuffixes(jobs: readonly JobLike[]): Map<string, string> {
  const byTitle = new Map<string, JobLike[]>();
  for (const job of jobs) {
    const key = jobTitle(job).text;
    const group = byTitle.get(key);
    if (group) group.push(job);
    else byTitle.set(key, [job]);
  }
  const suffixes = new Map<string, string>();
  for (const group of byTitle.values()) {
    if (group.length < 2) continue;
    const sessions = new Map<string, number>();
    for (const job of group) {
      const session = job.session?.trim();
      if (session) sessions.set(session, (sessions.get(session) ?? 0) + 1);
    }
    for (const job of group) {
      const session = job.session?.trim();
      suffixes.set(job.id, session && sessions.get(session) === 1 ? `session ${session}` : shortJobId(job.id));
    }
  }
  return suffixes;
}

/**
 * Title and secondary line for a job row. The secondary line keeps the agent (when the title
 * does not already name it), target, reasoning, relative time, session, and short ID.
 */
export function jobLabel(job: JobLike, now?: number, suffix?: string): JobLabelResult {
  const base = jobTitle(job);
  const title = suffix ? `${base.text} · ${suffix}` : base.text;
  const shortId = job.id ? shortJobId(job.id) : "";
  const session = job.session?.trim();

  const parts: string[] = [];
  if (!base.fallback && job.agent) parts.push(job.agent);
  if (job.target) parts.push(job.target);
  parts.push(formatReasoning(job.effective_reasoning));
  if (job.updated_at && !Number.isNaN(Date.parse(job.updated_at))) parts.push(formatRelativeTime(job.updated_at, now));
  if (session && suffix !== `session ${session}`) parts.push(`session ${session}`);
  if (shortId && !base.fallback && suffix !== shortId) parts.push(shortId);

  return {
    title,
    meta: parts.join(" · "),
  };
}

/** Must match `REMOVED_WORKTREES_GROUP` in `server/src/refract/api/http/repos.py`. */
export const REMOVED_WORKTREES_GROUP = "Removed worktrees";

export type RepoGroupable = {
  project_id?: string | null;
  project_root?: string | null;
  repo_root?: string | null;
  branch?: string | null;
  removed?: boolean | null;
  created_at?: string;
  updated_at?: string;
};

export type WorktreeGroup<T> = {
  key: string;
  root: string;
  label: string;
  isMain: boolean;
  removed: boolean;
  items: T[];
};

export type RepoGroup<T> = {
  root: string;
  name: string;
  isRemovedSentinel: boolean;
  allRemoved: boolean;
  worktrees: WorktreeGroup<T>[];
  total: number;
};

export function pathFolderName(path: string): string {
  return getProjectName(path);
}

export function normalizePathCompare(path: string): string {
  const normalized = path.replace(/\\/g, "/");
  return normalized.length > 1 ? normalized.replace(/\/+$/, "") : normalized;
}

function itemTimestamp(item: RepoGroupable): number {
  for (const candidate of [item.created_at, item.updated_at]) {
    if (candidate) {
      const parsed = Date.parse(candidate);
      if (!Number.isNaN(parsed)) return parsed;
    }
  }
  return Number.NEGATIVE_INFINITY;
}

export function groupJobsByRepo<T extends RepoGroupable>(items: readonly T[]): RepoGroup<T>[] {
  type WorktreeAccum = WorktreeGroup<T> & { newestMs: number; firstSeen: number };
  type RepoAccum = {
    root: string;
    name: string;
    isRemovedSentinel: boolean;
    worktrees: Map<string, WorktreeAccum>;
    newestMs: number;
    firstSeen: number;
    total: number;
  };

  const repoMap = new Map<string, RepoAccum>();
  let seen = 0;

  for (const item of items) {
    const projectRoot = item.project_root || "";
    const repoRoot = item.repo_root || projectRoot;
    const isRemovedSentinel = repoRoot === REMOVED_WORKTREES_GROUP;
    const ts = itemTimestamp(item);

    let repo = repoMap.get(repoRoot);
    if (!repo) {
      const name = !repoRoot ? "No project" : isRemovedSentinel ? REMOVED_WORKTREES_GROUP : getProjectName(repoRoot);
      repo = {
        root: repoRoot,
        name,
        isRemovedSentinel,
        worktrees: new Map(),
        newestMs: ts,
        firstSeen: seen++,
        total: 0,
      };
      repoMap.set(repoRoot, repo);
    } else if (ts > repo.newestMs) {
      repo.newestMs = ts;
    }
    repo.total += 1;

    const wtKey = projectRoot || item.project_id || "";
    const branch = item.branch?.trim() || "";
    const removed = Boolean(item.removed) || isRemovedSentinel;
    const isMain = !isRemovedSentinel && Boolean(repoRoot) && Boolean(projectRoot) && normalizePathCompare(projectRoot) === normalizePathCompare(repoRoot);

    let wt = repo.worktrees.get(wtKey);
    if (!wt) {
      const label = branch || (projectRoot ? getProjectName(projectRoot) : "No project");
      wt = {
        key: wtKey,
        root: projectRoot,
        label,
        isMain,
        removed,
        items: [],
        newestMs: ts,
        firstSeen: seen++,
      };
      repo.worktrees.set(wtKey, wt);
    } else {
      if (ts > wt.newestMs) wt.newestMs = ts;
      if (removed) wt.removed = true;
      if (!wt.label && branch) wt.label = branch;
    }
    wt.items.push(item);
  }

  const repos: (RepoGroup<T> & { newestMs: number; firstSeen: number })[] = [];
  for (const repo of repoMap.values()) {
    const sortedWorktrees = [...repo.worktrees.values()]
      .sort((a, b) => {
        if (a.removed !== b.removed) return a.removed ? 1 : -1;
        if (a.isMain !== b.isMain) return a.isMain ? -1 : 1;
        if (a.newestMs !== b.newestMs) return b.newestMs - a.newestMs;
        return a.firstSeen - b.firstSeen;
      })
      .map(({ newestMs: _newestMs, firstSeen: _firstSeen, ...rest }) => rest);

    repos.push({
      root: repo.root,
      name: repo.name,
      isRemovedSentinel: repo.isRemovedSentinel,
      allRemoved: sortedWorktrees.length > 0 && sortedWorktrees.every((wt) => wt.removed),
      worktrees: sortedWorktrees,
      total: repo.total,
      newestMs: repo.newestMs,
      firstSeen: repo.firstSeen,
    });
  }

  return repos
    .sort((a, b) => {
      if (a.allRemoved !== b.allRemoved) return a.allRemoved ? 1 : -1;
      if (a.isRemovedSentinel !== b.isRemovedSentinel) return a.isRemovedSentinel ? 1 : -1;
      if (a.newestMs !== b.newestMs) return b.newestMs - a.newestMs;
      return a.firstSeen - b.firstSeen;
    })
    .map(({ newestMs: _newestMs, firstSeen: _firstSeen, ...rest }) => rest);
}
