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
  has_pending_question: z.boolean().optional(),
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

export const JobDetailSchema = JobSummarySchema.extend({
  started_at: z.string().nullable(),
  finished_at: z.string().nullable(),
  prompt: z.string(),
  result: JobResultSchema,
  pending_question: PendingQuestionSchema.nullable(),
  timeout_s: z.number().nullish(),
  target_count: z.number().nullish(),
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

export const CARD_STATES = ["todo", "in_progress", "in_review", "done", "cancelled", "archived"] as const;
export const CardStateSchema = z.enum(CARD_STATES);
export type CardState = z.infer<typeof CardStateSchema>;

export const CardSummarySchema = z.object({
  id: z.string(),
  project_id: z.string(),
  project_root: z.string(),
  title: z.string(),
  state: CardStateSchema,
  job_ids: z.array(z.string()),
  created_at: z.string(),
  updated_at: z.string(),
  /** Sent with card lists; the moves the server allows from `state`. */
  next_states: z.array(CardStateSchema).optional(),
});
export type CardSummary = z.infer<typeof CardSummarySchema>;

export const CardOptionsSchema = z.object({
  projects: z.array(z.object({ id: z.string(), root: z.string() })),
});
export type CardOptions = z.infer<typeof CardOptionsSchema>;

export const CardsResponseSchema = z.object({
  cards: z.array(CardSummarySchema),
  truncated: z.boolean(),
  options: CardOptionsSchema,
});
export type CardsResponse = z.infer<typeof CardsResponseSchema>;

export const CardMoveSchema = z.object({
  from_state: CardStateSchema.nullable(),
  to_state: CardStateSchema,
  note: z.string(),
  at: z.string(),
});
export type CardMove = z.infer<typeof CardMoveSchema>;

export const CardJobSchema = z.object({
  id: z.string(),
  agent: z.string().nullable(),
  state: z.string().nullable(),
  target: z.string().nullable(),
  available: z.boolean(),
});
export type CardJob = z.infer<typeof CardJobSchema>;

export const CardDetailCardSchema = CardSummarySchema.extend({
  body: z.string(),
});
export type CardDetailCard = z.infer<typeof CardDetailCardSchema>;

export const CardDetailResponseSchema = z.object({
  card: CardDetailCardSchema,
  moves: z.array(CardMoveSchema),
  jobs: z.array(CardJobSchema),
  next_states: z.array(CardStateSchema),
});
export type CardDetailResponse = z.infer<typeof CardDetailResponseSchema>;

export const CardMoveResponseSchema = z.object({
  card: CardSummarySchema,
  moved: z.boolean(),
});
export type CardMoveResponse = z.infer<typeof CardMoveResponseSchema>;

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

export function moveCard(
  id: string,
  state: CardState,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<CardMoveResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(
    CardMoveResponseSchema,
    `${base}/cards/${encodeURIComponent(id)}/move`,
    {
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ state }),
      signal,
    },
    fetcher,
  );
}

export function getCards(
  project?: string,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<CardsResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  const query = project ? `?project=${encodeURIComponent(project)}` : "";
  return request(CardsResponseSchema, `${base}/cards${query}`, { signal }, fetcher);
}

export function getCard(
  id: string,
  fetcherOrSignal?: typeof fetch | AbortSignal | { signal?: AbortSignal; fetcher?: typeof fetch },
  maybeSignal?: AbortSignal,
): Promise<CardDetailResponse> {
  const { fetcher, signal } = resolveRequestOptions(fetcherOrSignal, maybeSignal);
  return request(CardDetailResponseSchema, `${base}/cards/${encodeURIComponent(id)}`, { signal }, fetcher);
}
