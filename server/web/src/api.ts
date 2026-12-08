import { z } from "zod";

export const JobSummarySchema = z.object({
  id: z.string(),
  state: z.string(),
  project_id: z.string().nullable(),
  project_root: z.string().nullable(),
  agent: z.string().nullable(),
  profile: z.string().nullable(),
  target: z.string().nullable(),
  session: z.string().nullable(),
  from_job: z.string(),
  failure_kind: z.string().nullable(),
  created_at: z.string(),
  updated_at: z.string(),
});
export type JobSummary = z.infer<typeof JobSummarySchema>;

export const JobOptionsSchema = z.object({
  states: z.array(z.string()),
  projects: z.array(z.object({ id: z.string(), root: z.string() })),
  agents: z.array(z.string()),
  targets: z.array(z.string()),
});
export type JobOptions = z.infer<typeof JobOptionsSchema>;

export const JobPageSchema = z.object({
  jobs: z.array(JobSummarySchema),
  next_cursor: z.string().nullable(),
  options: JobOptionsSchema,
});
export type JobPage = z.infer<typeof JobPageSchema>;

export const JobResultSchema = z.object({
  text: z.string().nullable(),
  error: z.string().nullable(),
  failure_kind: z.string().nullable(),
  model: z.string().nullable(),
  duration_ms: z.number().nullable(),
  tokens: z.record(z.string(), z.number().nullable()),
});
export type JobResult = z.infer<typeof JobResultSchema>;

export const PendingQuestionSchema = z.object({
  question_id: z.string(),
  text: z.string(),
});
export type PendingQuestion = z.infer<typeof PendingQuestionSchema>;

export const StepStatusSchema = z.enum(["pending", "in_progress", "done", "skipped", "failed"]);
export type StepStatus = z.infer<typeof StepStatusSchema>;

export const StepSchema = z.object({
  title: z.string(),
  status: StepStatusSchema,
});
export type Step = z.infer<typeof StepSchema>;

export const StepsSchema = z.array(StepSchema);
export type Steps = z.infer<typeof StepsSchema>;

export const JobDetailSchema = JobSummarySchema.extend({
  started_at: z.string().nullable(),
  finished_at: z.string().nullable(),
  prompt: z.string(),
  result: JobResultSchema,
  pending_question: PendingQuestionSchema.nullable(),
  steps: StepsSchema.nullish(),
  timeout_s: z.number().nullish(),
  target_count: z.number().nullish(),
  reasoning: z.string().nullish(),
});
export type JobDetail = z.infer<typeof JobDetailSchema>;

export const StreamEventSchema = z.object({ ts: z.number().optional().catch(undefined) }).catchall(z.unknown());

export const OutputPageSchema = z.object({
  events: z.array(StreamEventSchema),
  next: z.number(),
  has_more: z.boolean(),
  available: z.boolean(),
  state: z.string(),
  terminal: z.boolean(),
});
export type OutputPage = z.infer<typeof OutputPageSchema>;

export const JobActionResponseSchema = z.object({
  job_id: z.string(),
  state: z.string(),
  success: z.boolean().optional(),
  from_job: z.string().optional(),
});
export type JobActionResponse = z.infer<typeof JobActionResponseSchema>;

export const QuotaWindowSchema = z.object({
  id: z.string(),
  label: z.string(),
  used_percent: z.number(),
  window_minutes: z.number().nullable(),
  resets_at: z.string().nullable(),
});
export type QuotaWindow = z.infer<typeof QuotaWindowSchema>;

export const QuotaStatusSchema = z.enum(["ok", "disabled", "no_login", "login_expired", "unavailable", "error"]);
export type QuotaStatus = z.infer<typeof QuotaStatusSchema>;

export const ProviderQuotaSchema = z.object({
  id: z.string(),
  label: z.string(),
  status: QuotaStatusSchema.catch("error"),
  stale: z.boolean(),
  fetched_at: z.string().nullable(),
  hint: z.string().nullable(),
  windows: z.array(QuotaWindowSchema),
});
export type ProviderQuota = z.infer<typeof ProviderQuotaSchema>;

export const QuotasSchema = z.object({
  probing: z.boolean(),
  providers: z.array(ProviderQuotaSchema),
});
export type Quotas = z.infer<typeof QuotasSchema>;

export const TokenTotalsSchema = z.object({
  input: z.number(),
  uncached_input: z.number(),
  output: z.number(),
  cache_read: z.number(),
  cache_write: z.number(),
  jobs: z.number(),
  cache_hit_ratio: z.number(),
});
export type TokenTotals = z.infer<typeof TokenTotalsSchema>;

export const StatsBreakdownRowSchema = z.object({
  profile: z.string(),
  agent: z.string(),
  target: z.string(),
  state: z.string(),
  jobs: z.number(),
});
export type StatsBreakdownRow = z.infer<typeof StatsBreakdownRowSchema>;

export const StatsDailyCountsSchema = z.object({
  succeeded: z.number(),
  failed: z.number(),
});
export type StatsDailyCounts = z.infer<typeof StatsDailyCountsSchema>;

export const StatsSchema = z.object({
  days: z.number(),
  work_delegated: z.object({
    by_agent: z.record(z.string(), z.record(z.string(), z.number())),
    by_state: z.record(z.string(), z.number()),
    breakdown: z.array(StatsBreakdownRowSchema),
    worker_hours: z.number(),
    success_rate: z.number(),
    daily: z.record(z.string(), StatsDailyCountsSchema),
  }),
  failover_saves: z.object({
    skipped_targets: z.number(),
    retries: z.number(),
    attempts_by_reason: z.record(z.string(), z.number()),
    unknown_skipped_targets: z.number(),
    unknown_attempts: z.number(),
  }),
  tokens: z.object({
    by_backend: z.record(z.string(), TokenTotalsSchema),
    by_model: z.record(z.string(), TokenTotalsSchema),
    by_target: z.record(z.string(), TokenTotalsSchema),
  }),
});
export type Stats = z.infer<typeof StatsSchema>;

/** Job states after which a job never changes again (mirrors TERMINAL_STATES on the server). */
export const TERMINAL_JOB_STATES: ReadonlySet<string> = new Set(["succeeded", "failed", "cancelled", "interrupted"]);

export const isTerminalJobState = (state: string | null | undefined): boolean => state != null && TERMINAL_JOB_STATES.has(state);

export class DashboardApiError extends Error {
  constructor(
    message: string,
    public status: number,
    public code: string,
  ) {
    super(message);
    this.name = "DashboardApiError";
  }
}

const base = "/dashboard/api";

function resolveRequestOptions(
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): { fetcher: typeof fetch; signal?: AbortSignal } {
  if (typeof fetcherOrSignal === "function") {
    return { fetcher: fetcherOrSignal, signal: maybeSignal };
  }
  if (fetcherOrSignal && typeof fetcherOrSignal === "object") {
    if ("aborted" in fetcherOrSignal) {
      return { fetcher: fetch, signal: fetcherOrSignal as AbortSignal };
    }
    return {
      fetcher: fetcherOrSignal.fetcher ?? fetch,
      signal: fetcherOrSignal.signal ?? maybeSignal,
    };
  }
  return { fetcher: fetch, signal: maybeSignal };
}

async function request<T>(schema: z.ZodType<T>, url: string, init: RequestInit = {}, fetcher: typeof fetch = fetch): Promise<T> {
  const response = await fetcher(url, { ...init, cache: "no-store" });
  let data: unknown = null;
  try {
    data = await response.json();
  } catch {
    /* non-JSON error body */
  }
  if (!response.ok) {
    const errorData = data && typeof data === "object" ? (data as { error?: string; code?: string }) : null;
    throw new DashboardApiError(errorData?.error || `Dashboard request failed (${response.status})`, response.status, errorData?.code || "http_error");
  }
  if (data === null || typeof data !== "object") {
    throw new DashboardApiError("Dashboard returned an invalid response", response.status, "invalid_response");
  }
  const parsed = schema.safeParse(data);
  if (!parsed.success) {
    throw new DashboardApiError("Dashboard returned an invalid response", response.status, "invalid_response");
  }
  return parsed.data;
}

export function getJobs(
  filters: Record<string, string | undefined> = {},
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<JobPage> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(filters)) {
    if (value) query.set(key, value);
  }
  return request(JobPageSchema, `${base}/jobs${query.size ? `?${query}` : ""}`, { signal }, fetcher);
}

export function getJob(id: string, fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch }, maybeSignal?: AbortSignal): Promise<JobDetail> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(JobDetailSchema, `${base}/jobs/${encodeURIComponent(id)}`, { signal }, fetcher);
}

export function getJobOutput(
  id: string,
  after = 0,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<OutputPage> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(OutputPageSchema, `${base}/jobs/${encodeURIComponent(id)}/output?after=${after}`, { signal }, fetcher);
}

export function postJobAction(
  id: string,
  action: "cancel" | "answer",
  body: unknown = {},
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<JobActionResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(
    JobActionResponseSchema,
    `${base}/jobs/${encodeURIComponent(id)}/${action}`,
    {
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify(body ?? {}),
      signal,
    },
    fetcher,
  );
}

/** Queues a copy of a terminal job. `target` pins a target and `fresh` starts a new worker session. */
export function submitFromJob(
  fromJob: string,
  options: { target?: string; fresh?: boolean } = {},
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<JobActionResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(
    JobActionResponseSchema,
    `${base}/jobs`,
    {
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ from_job: fromJob, ...options }),
      signal,
    },
    fetcher,
  );
}

export function getQuotas(fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch }, maybeSignal?: AbortSignal): Promise<Quotas> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(QuotasSchema, `${base}/quotas`, { signal }, fetcher);
}

export function getStats(
  days: number,
  tzOffsetMinutes = 0,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<Stats> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  const query = new URLSearchParams({
    days: String(days),
    tz_offset_minutes: String(tzOffsetMinutes),
  });
  return request(StatsSchema, `${base}/stats?${query}`, { signal }, fetcher);
}
