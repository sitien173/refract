import { describe, expect, it, vi } from "vitest";
import { CardDetailResponseSchema, CardStateSchema, CardsResponseSchema, DashboardApiError, getJob, getJobOutput, getJobs, moveCard, postJobAction, submitFromJob } from "./api";

function response(status: number, body: unknown, json = vi.fn().mockResolvedValue(body)) {
  return { ok: status >= 200 && status < 300, status, json } as unknown as Response;
}

const sampleJobSummary = {
  id: "job-1",
  state: "running",
  project_id: null,
  project_root: null,
  agent: null,
  profile: null,
  target: null,
  session: null,
  from_job: "",
  failure_kind: null,
  created_at: "2026-11-07T00:00:00Z",
  updated_at: "2026-11-07T00:00:00Z",
};

const sampleJobDetail = {
  ...sampleJobSummary,
  started_at: null,
  finished_at: null,
  prompt: "test prompt",
  result: {
    text: null,
    error: null,
    failure_kind: null,
    model: null,
    duration_ms: null,
    tokens: {},
  },
  pending_question: null,
};

const sampleOutputPage = { events: [], next: 0, has_more: false, available: true, state: "running", terminal: false };

describe("dashboard API", () => {
  it("uses encoded identifiers and no-store cache", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { jobs: [sampleJobSummary], next_cursor: null, options: { states: [], projects: [], agents: [], targets: [] } }));
    await getJobs({ state: "running" }, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenCalledWith(expect.stringContaining("state=running"), expect.objectContaining({ cache: "no-store" }));
    fetcher.mockClear();
    fetcher.mockResolvedValue(response(200, sampleJobDetail));
    await getJob("a/b?c", fetcher as typeof fetch);
    expect(fetcher.mock.calls[0][0]).toBe("/dashboard/api/jobs/a%2Fb%3Fc");
    expect(fetcher.mock.calls[0][1]).toMatchObject({ cache: "no-store" });
  });

  it("keeps has_pending_question optional on job summaries, parses booleans, rejects non-booleans, and sends active=1&limit=200", async () => {
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(
        response(200, {
          jobs: [sampleJobSummary, { ...sampleJobSummary, id: "job-2", has_pending_question: true }, { ...sampleJobSummary, id: "job-3", has_pending_question: false }],
          next_cursor: null,
          options: { states: [], projects: [], agents: [], targets: [] },
        }),
      )
      .mockResolvedValueOnce(
        response(200, {
          jobs: [{ ...sampleJobSummary, has_pending_question: 1 }],
          next_cursor: null,
          options: { states: [], projects: [], agents: [], targets: [] },
        }),
      );

    const page = await getJobs({ active: "1", limit: "200" }, fetcher as typeof fetch);
    expect(fetcher).toHaveBeenCalledWith("/dashboard/api/jobs?active=1&limit=200", expect.objectContaining({ cache: "no-store" }));
    expect(page.jobs[0].has_pending_question).toBeUndefined();
    expect(page.jobs[1].has_pending_question).toBe(true);
    expect(page.jobs[2].has_pending_question).toBe(false);

    await expect(getJobs({ active: "1" }, fetcher as typeof fetch)).rejects.toMatchObject({ status: 200, code: "invalid_response" });
  });

  it("keeps timeout_s and target_count optional on job detail and parses them when present", async () => {
    const fetcher = vi
      .fn()
      .mockResolvedValueOnce(response(200, sampleJobDetail))
      .mockResolvedValueOnce(response(200, { ...sampleJobDetail, timeout_s: 900, target_count: 2 }));
    const legacy = await getJob("j1", fetcher as typeof fetch);
    expect(legacy.timeout_s).toBeUndefined();
    expect(legacy.target_count).toBeUndefined();
    const current = await getJob("j1", fetcher as typeof fetch);
    expect(current).toMatchObject({ timeout_s: 900, target_count: 2 });
  });

  it("preserves event ts on output pages and parses events with a missing or invalid ts", async () => {
    const events = [
      { kind: "notice", ts: 1790000000000, data: {} },
      { kind: "notice", data: {} },
    ];
    const fetcher = vi.fn().mockResolvedValue(response(200, { ...sampleOutputPage, events }));
    const page = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(page.events[0].ts).toBe(1790000000000);
    expect(page.events[1].ts).toBeUndefined();
    fetcher.mockResolvedValue(
      response(200, {
        ...sampleOutputPage,
        events: [
          { kind: "notice", ts: "soon" },
          { kind: "notice", ts: null },
          { kind: "notice", ts: 7 },
        ],
      }),
    );
    const bad = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(bad.events.map((e) => e.ts)).toEqual([undefined, undefined, 7]);
    expect(bad.events[0].kind).toBe("notice");
  });

  it("posts answer JSON with question_id and answer and CSRF headers", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { job_id: "j1", state: "running", success: true }));
    await postJobAction("j1", "answer", { question_id: "q1", answer: "yes" }, fetcher as typeof fetch);
    expect(fetcher.mock.calls[0][1]).toMatchObject({
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ question_id: "q1", answer: "yes" }),
      cache: "no-store",
    });
  });

  it("posts a copy of a job to the jobs route with CSRF headers", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { job_id: "j2", state: "queued", from_job: "j1" }));
    await expect(submitFromJob("j1", {}, fetcher as typeof fetch)).resolves.toEqual({ job_id: "j2", state: "queued", from_job: "j1" });
    expect(fetcher.mock.calls[0][0]).toBe("/dashboard/api/jobs");
    expect(fetcher.mock.calls[0][1]).toMatchObject({
      method: "POST",
      headers: { "X-Refract-Dashboard": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ from_job: "j1" }),
    });
    await submitFromJob("j1", { target: "pi", fresh: true }, fetcher as typeof fetch);
    expect(fetcher.mock.calls[1][1]).toMatchObject({ body: JSON.stringify({ from_job: "j1", target: "pi", fresh: true }) });
  });

  it("surfaces the error code of a rejected copy", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(409, { error: "Job is not finished", code: "invalid_state" }));
    await expect(submitFromJob("j1", {}, fetcher as typeof fetch)).rejects.toMatchObject({ status: 409, code: "invalid_state" });
  });

  it("preserves status and error code for JSON errors including 409", async () => {
    for (const [status, code] of [
      [400, "bad_request"],
      [409, "invalid_state"],
    ] as const) {
      const fetcher = vi.fn().mockResolvedValue(response(status, { error: "Request failed", code }));
      try {
        await postJobAction("j1", "answer", {}, fetcher as typeof fetch);
        throw Error("expected rejection");
      } catch (error) {
        expect(error).toMatchObject({ status, code });
      }
    }
  });

  it("handles non-JSON error bodies without losing HTTP status", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(502, null, vi.fn().mockRejectedValue(Error("Unexpected token"))));
    try {
      await getJobs({}, fetcher as typeof fetch);
      throw Error("expected rejection");
    } catch (error) {
      expect(error).toMatchObject({ status: 502 });
      expect(error).toBeInstanceOf(Error);
    }
  });

  it("throws DashboardApiError with invalid_response when payload fails schema validation", async () => {
    const fetcher = vi.fn().mockResolvedValue(response(200, { invalid_field: "unexpected" }));
    try {
      await getJob("job-1", fetcher as typeof fetch);
      throw new Error("expected rejection");
    } catch (error) {
      expect(error).toBeInstanceOf(DashboardApiError);
      expect(error).toMatchObject({ status: 200, code: "invalid_response" });
    }
  });

  it("passes AbortSignal to fetch across all API calls", async () => {
    const controller = new AbortController();
    const signal = controller.signal;

    const fetcher = vi.fn().mockImplementation((url: string) => {
      if (url.includes("/output")) {
        return Promise.resolve(response(200, { events: [], next: 0, has_more: false, available: true, state: "running", terminal: false }));
      }
      if (url.includes("/jobs/") && url.includes("/cancel")) {
        return Promise.resolve(response(200, { job_id: "j1", state: "cancelled", success: true }));
      }
      if (url.includes("/jobs/")) {
        return Promise.resolve(response(200, sampleJobDetail));
      }
      return Promise.resolve(response(200, { jobs: [], next_cursor: null, options: { states: [], projects: [], agents: [], targets: [] } }));
    });

    await getJobs({}, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getJob("j1", fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await getJobOutput("j1", 0, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));

    await postJobAction("j1", "cancel", {}, fetcher as typeof fetch, signal);
    expect(fetcher).toHaveBeenLastCalledWith(expect.any(String), expect.objectContaining({ signal }));
  });

  it("accepts lenient schemas: extra fields and record event payloads", async () => {
    const fetcher = vi.fn().mockImplementation((url: string) => {
      if (url.includes("/output")) {
        return Promise.resolve(
          response(200, {
            events: [{ kind: "custom", seq: 1, extra_nested: { foo: "bar" } }],
            next: 1,
            has_more: false,
            available: true,
            state: "running",
            terminal: false,
            extra_output_field: "ignored",
          }),
        );
      }
      return Promise.resolve(response(200, {}));
    });

    const output = await getJobOutput("j1", 0, fetcher as typeof fetch);
    expect(output.events[0]).toMatchObject({ kind: "custom", seq: 1 });
  });

  it("validates card list and detail schemas", () => {
    const validCard = {
      id: "card-1",
      project_id: "p1",
      project_root: "/path/to/p1",
      title: "Card 1",
      state: "todo",
      job_ids: ["job-1"],
      created_at: "2026-11-08T00:00:00Z",
      updated_at: "2026-11-08T00:00:00Z",
    };
    const validList = {
      cards: [validCard, { ...validCard, id: "card-2", state: "in_review" }, { ...validCard, id: "card-3", state: "done" }, { ...validCard, id: "card-4", state: "cancelled" }],
      truncated: false,
      options: { projects: [{ id: "p1", root: "/path/to/p1" }] },
    };
    expect(CardsResponseSchema.safeParse(validList).success).toBe(true);

    const validDetail = {
      card: { ...validCard, body: "Detailed description" },
      moves: [
        { from_state: null, to_state: "todo", note: "Created", at: "2026-11-08T00:00:00Z" },
        { from_state: "todo", to_state: "in_progress", note: "Started", at: "2026-11-08T01:00:00Z" },
      ],
      jobs: [
        { id: "job-1", agent: "build", state: "succeeded", target: "local", available: true },
        { id: "job-pruned", agent: null, state: null, target: null, available: false },
      ],
      next_states: ["in_review", "cancelled"],
    };
    expect(CardDetailResponseSchema.safeParse(validDetail).success).toBe(true);
    expect(CardDetailResponseSchema.safeParse({ ...validDetail, next_states: ["bogus"] }).success).toBe(false);

    // Rejects a card without state
    const { state: _, ...withoutState } = validCard;
    expect(CardsResponseSchema.safeParse({ ...validList, cards: [withoutState] }).success).toBe(false);

    // Rejects a state outside the six values
    expect(CardStateSchema.safeParse("unknown_state").success).toBe(false);
    expect(CardsResponseSchema.safeParse({ ...validList, cards: [{ ...validCard, state: "unknown_state" }] }).success).toBe(false);
  });

  it("posts a card move with the dashboard headers and parses the moved card", async () => {
    const card = {
      id: "card/1",
      project_id: "p1",
      project_root: "/repo",
      title: "T",
      state: "archived",
      job_ids: [],
      created_at: "2026-11-08T00:00:00Z",
      updated_at: "2026-11-08T00:00:00Z",
    };
    const fetcher = vi.fn().mockResolvedValue(response(200, { card, moved: true }));
    await expect(moveCard("card/1", "archived", fetcher as typeof fetch)).resolves.toEqual({ card, moved: true });
    expect(fetcher).toHaveBeenCalledWith(
      "/dashboard/api/cards/card%2F1/move",
      expect.objectContaining({ method: "POST", body: JSON.stringify({ state: "archived" }), headers: expect.objectContaining({ "X-Refract-Dashboard": "1" }) }),
    );

    fetcher.mockResolvedValue(response(409, { error: "cannot move from todo to done; current state todo", code: "invalid_state" }));
    await expect(moveCard("card/1", "done", fetcher as typeof fetch)).rejects.toMatchObject({ status: 409, code: "invalid_state" });
  });
});
