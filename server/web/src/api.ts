import { z } from "zod";

export const JobSummarySchema = z.object({
  id: z.string(),
  state: z.string(),
  project_id: z.string().nullable(),
  project_root: z.string().nullable(),
  repo_root: z.string().nullish(),
  branch: z.string().nullish(),
  removed: z.boolean().nullish(),
  agent: z.string().nullable(),
  profile: z.string().nullable(),
  target: z.string().nullable(),
  effective_reasoning: z.string().nullish(),
  dismissed: z.boolean().nullish(),
  session: z.string().nullable(),
  from_job: z.string(),
  failure_kind: z.string().nullable(),
  created_at: z.string(),
  updated_at: z.string(),
  /** Short label: "<board> · Phase <N>: <title>" for a board job, else the first prompt line, or null. */
  title: z.string().nullish(),
  /** True for a host agent job, which the dashboard can cancel and cannot retry. */
  host: z.boolean().nullish(),
});
export type JobSummary = z.infer<typeof JobSummarySchema>;

export const RepoWorktreeOptionSchema = z.object({
  project_id: z.string(),
  root: z.string(),
  branch: z.string(),
  removed: z.boolean(),
});
export type RepoWorktreeOption = z.infer<typeof RepoWorktreeOptionSchema>;

export const RepoOptionSchema = z.object({
  root: z.string(),
  worktrees: z.array(RepoWorktreeOptionSchema),
});
export type RepoOption = z.infer<typeof RepoOptionSchema>;

export const JobOptionsSchema = z.object({
  states: z.array(z.string()),
  projects: z.array(z.object({ id: z.string(), root: z.string() })),
  repos: z.array(RepoOptionSchema).nullish(),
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
  /** When the question times out, on the server clock, or null when it has no deadline. */
  expires_at: z.string().nullish(),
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

export const AttemptTokensSchema = z.object({
  context_used: z.number().nullish(),
  context_window: z.number().nullish(),
  input: z.number().nullish(),
  output: z.number().nullish(),
  cache_read: z.number().nullish(),
  cache_write: z.number().nullish(),
});
export type AttemptTokens = z.infer<typeof AttemptTokensSchema>;

export const AttemptSchema = z.object({
  seq: z.number(),
  reason: z.string(),
  target: z.string(),
  backend: z.string(),
  model: z.string().nullable(),
  reasoning: z.string().nullish(),
  state: z.string(),
  failure_kind: z.string().nullable(),
  started_at: z.string(),
  finished_at: z.string().nullable(),
  duration_ms: z.number().nullable(),
  replay_safe: z.boolean(),
  tokens: AttemptTokensSchema.nullish(),
  /** The worker CLI session of this attempt, or null when none was recorded. A fresh-session retry starts a new one. */
  backend_session_id: z.string().nullish(),
});
export type Attempt = z.infer<typeof AttemptSchema>;

export const JobDetailSchema = JobSummarySchema.extend({
  started_at: z.string().nullable(),
  finished_at: z.string().nullable(),
  prompt: z.string(),
  result: JobResultSchema,
  pending_question: PendingQuestionSchema.nullable(),
  steps: StepsSchema.nullish(),
  attempts: z.array(AttemptSchema).nullish(),
  timeout_s: z.number().nullish(),
  target_count: z.number().nullish(),
  reasoning: z.string().nullish(),
  /** The worker CLI session of the latest attempt that recorded one, or null. Older servers omit it. */
  backend_session_id: z.string().nullish(),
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

/** One time bucket of the daily series; only `lib/series` still reads it. */
export type StatsSeriesBucket = {
  start_s: number;
  jobs_finished_by_state: Record<string, number>;
  success_rate_by_target: Record<string, number | null>;
  mean_attempt_duration_ms_by_project: Record<string, number | null>;
  tokens_by_model: Record<string, { total: number; cache_hit_ratio: number | null }>;
  attempts_by_reason: Record<string, number>;
  new_sessions_by_target?: Record<string, number>;
  new_sessions_unknown?: number;
};

export const OverviewStepsSummarySchema = z.object({
  done: z.number(),
  total: z.number(),
  current: z.string().nullable(),
});
export type OverviewStepsSummary = z.infer<typeof OverviewStepsSummarySchema>;

export const OverviewActiveJobSchema = z.object({
  id: z.string(),
  state: z.string(),
  agent: z.string().nullable(),
  title: z.string().nullish(),
  profile: z.string().nullable(),
  target: z.string().nullable(),
  effective_reasoning: z.string().nullish(),
  project_root: z.string().nullable(),
  created_at: z.string(),
  started_at: z.string().nullable(),
  attempt_seq: z.number().nullable(),
  attempt_started_at: z.string().nullable(),
  timeout_s: z.number(),
  deadline_at: z.string().nullable(),
  steps: OverviewStepsSummarySchema.nullable(),
  pending_question: PendingQuestionSchema.nullable(),
  repo_root: z.string().nullish(),
  branch: z.string().nullish(),
});
export type OverviewActiveJob = z.infer<typeof OverviewActiveJobSchema>;

export const OverviewFailureJobSchema = z.object({
  id: z.string(),
  agent: z.string().nullable(),
  target: z.string().nullable(),
  failure_kind: z.string().nullable(),
  title: z.string().nullish(),
  /** First line of the job error, redacted and cut to 200 characters, or null when the job has no error text. */
  error_head: z.string().nullish(),
  finished_at: z.string(),
  project_root: z.string().nullish(),
  repo_root: z.string().nullish(),
});
export type OverviewFailureJob = z.infer<typeof OverviewFailureJobSchema>;

export const CoordinatorProgressSchema = z.object({
  repo_root: z.string(),
  title: z.string(),
  steps: StepsSchema,
  first_seen_at: z.string(),
  updated_at: z.string(),
  finished_at: z.string().nullable(),
  branch: z.string().nullish(),
  main_repo_root: z.string().nullish(),
});
export type CoordinatorProgress = z.infer<typeof CoordinatorProgressSchema>;

export const OverviewSchema = z.object({
  now: z.string(),
  counts: z.object({
    running: z.number(),
    queued: z.number(),
  }),
  active: z.array(OverviewActiveJobSchema),
  coordinator_progress: z.array(CoordinatorProgressSchema).nullish(),
  recent_failures: z.object({
    since: z.string(),
    count: z.number(),
    jobs: z.array(OverviewFailureJobSchema),
  }),
});
export type Overview = z.infer<typeof OverviewSchema>;

export const LiveEventSchema = z.object({
  seq: z.number(),
  ts: z.union([z.number(), z.string()]).nullable(),
  kind: z.string(),
  text: z.string(),
});
export type LiveEvent = z.infer<typeof LiveEventSchema>;

export const LiveJobSchema = z.object({
  id: z.string(),
  state: z.string(),
  agent: z.string().nullable(),
  profile: z.string().nullable(),
  target: z.string().nullable(),
  model: z.string().nullable(),
  project_root: z.string().nullable(),
  started_at: z.string().nullable(),
  updated_at: z.string(),
  steps: StepsSchema.nullable(),
  events_committed: z.number(),
  pending_question: z.boolean(),
  latest: z.array(LiveEventSchema),
});
export type LiveJob = z.infer<typeof LiveJobSchema>;

export const LiveSchema = z.object({
  generated_at: z.string(),
  counts: z.object({
    running: z.number(),
    queued: z.number(),
  }),
  jobs: z.array(LiveJobSchema),
});
export type Live = z.infer<typeof LiveSchema>;

export const JobActionResponseSchema = z.object({
  job_id: z.string(),
  state: z.string(),
  success: z.boolean().optional(),
  from_job: z.string().optional(),
});
export type JobActionResponse = z.infer<typeof JobActionResponseSchema>;

export const JobDismissResponseSchema = z.object({
  job_id: z.string(),
  dismissed: z.boolean(),
});
export type JobDismissResponse = z.infer<typeof JobDismissResponseSchema>;

export const ProgressCloseResponseSchema = z.object({
  closed: z.boolean(),
});
export type ProgressCloseResponse = z.infer<typeof ProgressCloseResponseSchema>;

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
  poll_interval_s: z.number().positive().optional(),
});
export type Quotas = z.infer<typeof QuotasSchema>;

export const UPDATE_VERSION_RE = /^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}$/;

export const UpdateStatusSchema = z.object({
  update_available: z.boolean(),
  latest_version: z.string().regex(UPDATE_VERSION_RE).nullable(),
});
export type UpdateStatus = z.infer<typeof UpdateStatusSchema>;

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

function apiError(response: Response, data: unknown): DashboardApiError {
  const errorData = data && typeof data === "object" ? (data as { error?: string; code?: string }) : null;
  return new DashboardApiError(errorData?.error || `Dashboard request failed (${response.status})`, response.status, errorData?.code || "http_error");
}

/** For routes that answer 204 with no body. */
async function requestNoContent(url: string, init: RequestInit, fetcher: typeof fetch): Promise<void> {
  const response = await fetcher(url, { ...init, cache: "no-store" });
  if (response.ok) return;
  let data: unknown = null;
  try {
    data = await response.json();
  } catch {
    /* non-JSON error body */
  }
  throw apiError(response, data);
}

async function request<T>(schema: z.ZodType<T>, url: string, init: RequestInit = {}, fetcher: typeof fetch = fetch): Promise<T> {
  const response = await fetcher(url, { ...init, cache: "no-store" });
  let data: unknown = null;
  try {
    data = await response.json();
  } catch {
    /* non-JSON error body */
  }
  if (!response.ok) throw apiError(response, data);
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
    if (key === "show_dismissed" || key === "show_removed") {
      if (value === "1") query.set(key, "1");
    } else if (value) {
      query.set(key, value);
    }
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

export function getOverview(fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch }, maybeSignal?: AbortSignal): Promise<Overview> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(OverviewSchema, `${base}/overview`, { signal }, fetcher);
}

export function getLive(fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch }, maybeSignal?: AbortSignal): Promise<Live> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(LiveSchema, `${base}/live`, { signal }, fetcher);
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

export function dismissJob(
  id: string,
  dismissed: boolean,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<JobDismissResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(
    JobDismissResponseSchema,
    `${base}/jobs/${encodeURIComponent(id)}/dismiss`,
    {
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ dismissed }),
      signal,
    },
    fetcher,
  );
}

/** Removes a Coordinator progress snapshot when the server still has the same `updated_at`. */
export function closeProgress(
  repoRoot: string,
  updatedAt: string,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<ProgressCloseResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(
    ProgressCloseResponseSchema,
    `${base}/progress/close`,
    {
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ repo_root: repoRoot, updated_at: updatedAt }),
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

export function getUpdate(fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch }, maybeSignal?: AbortSignal): Promise<UpdateStatus> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(UpdateStatusSchema, `${base}/update`, { signal }, fetcher);
}

export const SessionSchema = z.object({ login_required: z.boolean(), authenticated: z.boolean() });
export type Session = z.infer<typeof SessionSchema>;

export function getSession(fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch }, maybeSignal?: AbortSignal): Promise<Session> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(SessionSchema, `${base}/session`, { signal }, fetcher);
}

const DASHBOARD_WRITE_HEADERS = { "X-Refract-Dashboard": "1", "Content-Type": "application/json" };

/** Opens a remote session. The token goes only in the POST body; the server answers 204 and sets an HttpOnly cookie. */
export function login(token: string, fetcher: typeof fetch = fetch): Promise<void> {
  return requestNoContent(`${base}/login`, { method: "POST", headers: DASHBOARD_WRITE_HEADERS, body: JSON.stringify({ token }) }, fetcher);
}

export function logout(fetcher: typeof fetch = fetch): Promise<void> {
  return requestNoContent(`${base}/logout`, { method: "POST", headers: DASHBOARD_WRITE_HEADERS, body: "{}" }, fetcher);
}

/** True for the 401 the server sends to a remote client that has no valid session. */
export const isLoginRequiredError = (error: unknown): boolean => error instanceof DashboardApiError && error.status === 401 && error.code === "login_required";

export const SessionAskOptionSchema = z.object({
  label: z.string(),
  description: z.string().nullish(),
});
export type SessionAskOption = z.infer<typeof SessionAskOptionSchema>;

export const SessionAskQuestionSchema = z.object({
  question: z.string(),
  header: z.string().nullish(),
  options: z.array(SessionAskOptionSchema),
  multiSelect: z.boolean().nullish(),
});
export type SessionAskQuestion = z.infer<typeof SessionAskQuestionSchema>;

export const SessionAskSchema = z
  .object({
    id: z.string(),
    kind: z.enum(["question", "reply", "permission"]),
    request_id: z.string().optional(),
    tool_name: z.string().optional(),
    description: z.string().optional(),
    input_preview: z.string().optional(),
    session_id: z.string(),
    cwd: z.string(),
    questions: z.array(SessionAskQuestionSchema),
    message: z.string(),
    created_at: z.string(),
    deadline_at: z.string(),
  })
  .refine((ask) => ask.kind !== "permission" || [ask.request_id, ask.tool_name, ask.description, ask.input_preview].every((field) => field !== undefined));
export type SessionAsk = z.infer<typeof SessionAskSchema>;

export const SessionAsksSchema = z.object({ items: z.array(SessionAskSchema) });
export type SessionAsks = z.infer<typeof SessionAsksSchema>;

export const SessionAskAnswerResponseSchema = z.object({ state: z.string() });

/** One answer: the chosen option labels and the free "Other" text. The server joins them with ", ". */
export type SessionAskAnswer = { labels: string[]; other?: string };
export type SessionAskAnswerBody = { answers: Record<string, SessionAskAnswer> } | { reply: string } | { verdict: "allow" | "deny" };

export function getSessionAsks(signal?: AbortSignal, fetcher: typeof fetch = fetch): Promise<SessionAsks> {
  return request(SessionAsksSchema, `${base}/session-questions`, { signal }, fetcher);
}

export function answerSessionAsk(id: string, body: SessionAskAnswerBody, fetcher: typeof fetch = fetch): Promise<{ state: string }> {
  return request(
    SessionAskAnswerResponseSchema,
    `${base}/session-questions/${encodeURIComponent(id)}/answer`,
    {
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify(body),
    },
    fetcher,
  );
}

export const MemoryEntrySchema = z.object({
  id: z.string(),
  kind: z.string(),
  /** `YYYY-MM-DD`, or null for a hand-written entry. */
  date: z.string().nullable(),
  confidence: z.string(),
  title: z.string(),
  reason: z.string(),
  pinned: z.boolean(),
});
export type MemoryEntry = z.infer<typeof MemoryEntrySchema>;

export const MemoryScopeSchema = z.object({
  tier: z.string(),
  /** The directory name of a repository, or empty for the global tier. */
  key: z.string(),
  /** The repository root, or empty when the file does not name it. */
  root: z.string(),
  active: z.array(MemoryEntrySchema),
  superseded: z.array(MemoryEntrySchema),
  /** The headings of the sections that the server cannot read. */
  unreadable: z.array(z.string()),
  error: z.string().nullable(),
});
export type MemoryScope = z.infer<typeof MemoryScopeSchema>;

export const MemoryResponseSchema = z.object({ scopes: z.array(MemoryScopeSchema) });
export type MemoryResponse = z.infer<typeof MemoryResponseSchema>;

export function getMemory(signal?: AbortSignal, fetcher: typeof fetch = fetch): Promise<MemoryResponse> {
  return request(MemoryResponseSchema, `${base}/memory`, { signal }, fetcher);
}

export const BoardSummarySchema = z.object({
  id: z.string(),
  project: z.string(),
  slug: z.string(),
  status: z.string(),
  current_phase: z.number().nullable().catch(null),
  updated_at: z.string(),
  current_phase_title: z.string().nullish(),
  phases_done: z.number().nullish(),
  phases_total: z.number().nullish(),
});
export type BoardSummary = z.infer<typeof BoardSummarySchema>;

export const BoardsResponseSchema = z.object({ boards: z.array(BoardSummarySchema) });
export type BoardsResponse = z.infer<typeof BoardsResponseSchema>;

export const BoardPhaseSchema = z.object({
  number: z.number(),
  title: z.string(),
  status: z.string(),
  files: z.array(z.string()),
  depends_on: z.array(z.number()),
  base_checkpoint: z.string().nullable(),
  impl_checkpoint: z.string().nullable(),
  impl_job: z.string().nullable(),
  review_job: z.string().nullable(),
  updated_at: z.string(),
});
export type BoardPhase = z.infer<typeof BoardPhaseSchema>;

export const BoardPostSchema = z.object({
  id: z.number(),
  phase: z.number().nullable(),
  author_kind: z.string(),
  author_job_id: z.string().nullable(),
  kind: z.string(),
  body: z.string(),
  mentions: z.array(z.string()),
  created_at: z.string(),
});
export type BoardPost = z.infer<typeof BoardPostSchema>;

export const BoardCheckpointSchema = z.object({
  id: z.string(),
  phase: z.number().nullable(),
  label: z.string(),
  manifest_sha: z.string(),
  files: z.number(),
  bytes: z.number(),
  created_at: z.string(),
});
export type BoardCheckpoint = z.infer<typeof BoardCheckpointSchema>;

export const BoardJobSchema = z.object({
  id: z.string(),
  phase: z.number().nullable(),
  agent: z.string(),
  state: z.string(),
  failure_kind: z.string().nullable(),
  created_at: z.string(),
  started_at: z.string().nullable(),
  finished_at: z.string().nullable(),
  updated_at: z.string(),
  target: z.string().nullable(),
  model: z.string().nullable(),
  /** "<board> · Phase <N>: <title>", or the first prompt line. Older servers omit it. */
  title: z.string().nullish(),
  /** The worker CLI session of the latest attempt that recorded one, or null. Older servers omit it. */
  backend_session_id: z.string().nullish(),
});
export type BoardJob = z.infer<typeof BoardJobSchema>;

export const BoardDetailSchema = z.object({
  board: BoardSummarySchema.extend({
    revision: z.number(),
    state: z.record(z.string(), z.unknown()),
    phases: z.array(BoardPhaseSchema),
    claims: z.record(z.string(), z.array(z.string())),
    created_at: z.string(),
  }),
  checkpoints: z.array(BoardCheckpointSchema),
  posts: z.array(BoardPostSchema),
  /** Each job bound to the board, in creation order. Older servers omit it. */
  jobs: z.array(BoardJobSchema).nullish(),
  next_after: z.number(),
});
export type BoardDetail = z.infer<typeof BoardDetailSchema>;

export const BoardDiffSchema = z.object({
  changed: z.array(z.object({ path: z.string(), status: z.string(), binary: z.boolean() })),
  patch: z.string(),
  truncated: z.boolean(),
});
export type BoardDiff = z.infer<typeof BoardDiffSchema>;

export function getBoards(signal?: AbortSignal, fetcher: typeof fetch = fetch): Promise<BoardsResponse> {
  return request(BoardsResponseSchema, `${base}/boards`, { signal }, fetcher);
}

/** The server's largest page of board posts. */
const BOARD_PAGE_POSTS = 500;

/** Follows next_after until a short page, so the result holds every post. */
export async function getBoard(id: string, signal?: AbortSignal, fetcher: typeof fetch = fetch): Promise<BoardDetail> {
  const url = `${base}/boards/${encodeURIComponent(id)}`;
  const posts: BoardPost[] = [];
  let page: BoardDetail;
  let after = 0;
  do {
    const query = new URLSearchParams({ after: String(after), limit: String(BOARD_PAGE_POSTS) });
    page = await request(BoardDetailSchema, `${url}?${query}`, { signal }, fetcher);
    posts.push(...page.posts);
    after = page.next_after;
  } while (page.posts.length === BOARD_PAGE_POSTS);
  return { ...page, posts };
}

export const JournalPhaseSchema = z.object({
  number: z.number(),
  title: z.string(),
  status: z.string(),
  summary: z.string().nullable(),
  spec_status: z.string().nullable(),
  quality_status: z.string().nullable(),
  base_checkpoint: z.string().nullable(),
  impl_checkpoint: z.string().nullable(),
  impl_job: z.string().nullable(),
  review_job: z.string().nullable(),
  files: z.array(z.string()),
  depends_on: z.array(z.number()),
  claims: z.array(z.string()),
  updated_at: z.string(),
});

export const JournalJobSchema = z.object({
  id: z.string(),
  agent: z.string(),
  state: z.string(),
  target: z.string().nullable(),
  model: z.string().nullable(),
  started_at: z.string().nullable(),
  finished_at: z.string().nullable(),
  tokens: z.object({
    context_used: z.number().nullable(),
    context_window: z.number().nullable(),
    input: z.number().nullable(),
    output: z.number().nullable(),
    cache_read: z.number().nullable(),
    cache_write: z.number().nullable(),
  }),
});
export type JournalJob = z.infer<typeof JournalJobSchema>;

export const JournalPostSchema = z.object({
  id: z.number(),
  phase: z.number().nullable(),
  kind: z.string(),
  author_kind: z.string(),
  author_job_id: z.string().nullable(),
  mentions: z.array(z.string()),
  created_at: z.string(),
  size_bytes: z.number(),
  first_line: z.string(),
});
export type JournalPost = z.infer<typeof JournalPostSchema>;

export const PhaseJournalSchema = z.object({
  phase: JournalPhaseSchema,
  jobs: z.array(JournalJobSchema),
  posts: z.array(JournalPostSchema),
});
export type PhaseJournal = z.infer<typeof PhaseJournalSchema>;

export function getPhaseJournal(boardId: string, phase: number, signal?: AbortSignal, fetcher: typeof fetch = fetch): Promise<PhaseJournal> {
  return request(PhaseJournalSchema, `${base}/boards/${encodeURIComponent(boardId)}/phases/${phase}/journal`, { signal }, fetcher);
}

export function getBoardDiff(id: string, baseId: string, targetId: string, signal?: AbortSignal, fetcher: typeof fetch = fetch): Promise<BoardDiff> {
  const query = new URLSearchParams({ base: baseId, target: targetId });
  return request(BoardDiffSchema, `${base}/boards/${encodeURIComponent(id)}/diff?${query}`, { signal }, fetcher);
}
