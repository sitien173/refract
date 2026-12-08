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
  agent: string | null;
  session?: string | null;
  target: string | null;
  updated_at?: string;
  created_at?: string;
};

export type JobLabelResult = {
  title: string;
  meta: string;
};

export type ProjectGroup<T> = {
  root: string;
  name: string;
  items: T[];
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

export function jobFailureKind(job: { state: string; failure_kind?: string | null }): string | null {
  return job.state === "failed" && job.failure_kind ? job.failure_kind : null;
}

export function jobLabel(job: JobLike, now?: number): JobLabelResult {
  const agent = job.agent || "job";
  const title = job.session ? `${agent} · ${job.session}` : agent;

  const parts: string[] = [];
  if (job.target) parts.push(job.target);
  if (job.updated_at && !Number.isNaN(Date.parse(job.updated_at))) parts.push(formatRelativeTime(job.updated_at, now));
  if (job.id) parts.push(job.id.slice(0, 8));

  return {
    title,
    meta: parts.join(" · "),
  };
}

export function groupByProject<T>(items: readonly T[], rootOf: (item: T) => string | null | undefined): ProjectGroup<T>[] {
  const map = new Map<string, ProjectGroup<T>>();
  for (const item of items) {
    const root = rootOf(item) || "";
    let group = map.get(root);
    if (!group) {
      group = { root, name: root ? getProjectName(root) : "No project", items: [] };
      map.set(root, group);
    }
    group.items.push(item);
  }
  return [...map.values()];
}
