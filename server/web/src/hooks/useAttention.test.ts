import { focusManager } from "@tanstack/react-query";
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Overview, OverviewActiveJob, SessionAsk } from "../api";
import { settle } from "../test/async";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { useAttention } from "./useAttention";
import { type EventSourceLike, useServerEvents } from "./useServerEvents";

const api = vi.hoisted(() => ({ getOverview: vi.fn(), getSessionAsks: vi.fn() }));
vi.mock("../api", async (importOriginal) => ({ ...(await importOriginal<typeof import("../api")>()), ...api }));

const NOW = "2026-12-28T10:00:00.000Z";
const ask: SessionAsk = { id: "s", kind: "reply", session_id: "s1", cwd: "/w", questions: [], message: "Reply?", created_at: NOW, deadline_at: "2026-12-28T10:05:00.000Z" };
const questionJob = {
  id: "j",
  title: "Job j",
  timeout_s: 0,
  deadline_at: null,
  pending_question: { question_id: "q", text: "?", expires_at: null },
} as OverviewActiveJob;
// The browser clock of the test is an hour ahead of the server clock.
const slowJob = { id: "t", title: "Job t", timeout_s: 1000, deadline_at: "2026-12-28T10:03:00.000Z", pending_question: null } as OverviewActiveJob;
const overview = (active: OverviewActiveJob[]) => ({ now: NOW, active }) as Overview;

let source: EventSourceLike;
const create = () => {
  source = { onopen: null, onmessage: null, onerror: null, readyState: 0, close() {} };
  return source;
};
const emit = async (kind: string) => {
  act(() => source.onmessage?.({ data: JSON.stringify({ job_id: "j", kind }) }));
  await settle();
};

const setup = (enabled = true) =>
  renderHook(
    (props: { enabled: boolean }) => {
      useServerEvents(create);
      return useAttention(props);
    },
    { wrapper: createQueryWrapper(createTestQueryClient()), initialProps: { enabled } },
  );

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-28T11:00:00.000Z"));
  api.getOverview.mockReset().mockResolvedValue(overview([]));
  api.getSessionAsks.mockReset().mockResolvedValue({ items: [] });
});
afterEach(() => {
  focusManager.setFocused(undefined);
  vi.useRealTimers();
});

it("counts nothing when nothing waits", async () => {
  const { result } = setup();
  await settle();
  expect(result.current).toEqual({ items: [], count: 0, isError: false });
});

it("counts session asks, job questions, and near timeouts on the server clock", async () => {
  api.getOverview.mockResolvedValue(overview([questionJob, slowJob]));
  api.getSessionAsks.mockResolvedValue({ items: [ask] });
  const { result } = setup();
  await settle();
  expect(result.current.count).toBe(3);
  expect(result.current.items.map((item) => item.id)).toEqual(["timeout:t", "ask:s", "question:j"]);
});

it("reads again on a job event, a session question, and a resync, but not on a step, progress, or board event", async () => {
  setup();
  await settle();
  expect(api.getOverview).toHaveBeenCalledTimes(1);
  for (const kind of ["steps", "progress", "board"]) await emit(kind);
  expect(api.getOverview).toHaveBeenCalledTimes(1);
  for (const kind of ["queued", "running", "question", "answer", "terminal"]) await emit(kind);
  expect(api.getOverview).toHaveBeenCalledTimes(6);
  expect(api.getSessionAsks).toHaveBeenCalledTimes(1);
  await emit("session_question");
  expect(api.getSessionAsks).toHaveBeenCalledTimes(2);
  expect(api.getOverview).toHaveBeenCalledTimes(6);
  await emit("resync");
  expect(api.getOverview).toHaveBeenCalledTimes(7);
  expect(api.getSessionAsks).toHaveBeenCalledTimes(3);
  act(() => source.onopen?.());
  await settle();
  expect(api.getOverview).toHaveBeenCalledTimes(8);
});

it("counts a job that crosses the near-timeout limit while the tab is hidden", async () => {
  // The limit is 200 s before the deadline, so the job crosses it 5 s after the first read.
  const job = { ...slowJob, deadline_at: "2026-12-28T10:03:25.000Z" };
  api.getOverview.mockResolvedValue(overview([job]));
  const { result } = setup();
  await settle();
  expect(result.current.count).toBe(0);
  act(() => focusManager.setFocused(false));
  api.getOverview.mockResolvedValue({ ...overview([job]), now: "2026-12-28T10:00:30.000Z" });
  await settle(30_000);
  expect(api.getOverview).toHaveBeenCalledTimes(2);
  expect(api.getSessionAsks).toHaveBeenCalledTimes(1);
  expect(result.current.count).toBe(1);
});

it("drops a cleared question at the next poll", async () => {
  api.getOverview.mockResolvedValue(overview([questionJob]));
  const { result } = setup();
  await settle();
  expect(result.current.count).toBe(1);
  api.getOverview.mockResolvedValue(overview([]));
  await settle(30_000);
  expect(result.current.count).toBe(0);
});

it.each([
  ["jobs", () => api.getOverview],
  ["session asks", () => api.getSessionAsks],
])("counts nothing and reports an error when the %s request fails", async (_name, request) => {
  api.getOverview.mockResolvedValue(overview([questionJob]));
  api.getSessionAsks.mockResolvedValue({ items: [ask] });
  request().mockRejectedValue(new Error("boom"));
  const { result } = setup();
  await settle();
  expect(result.current).toEqual({ items: [], count: 0, isError: true });
});

it("sends no request while disabled and forgets the count when it becomes disabled", async () => {
  api.getOverview.mockResolvedValue(overview([questionJob]));
  const { result, rerender } = setup(false);
  await settle(60_000);
  expect(api.getOverview).not.toHaveBeenCalled();
  expect(api.getSessionAsks).not.toHaveBeenCalled();
  rerender({ enabled: true });
  await settle();
  expect(result.current.count).toBe(1);
  rerender({ enabled: false });
  expect(result.current.count).toBe(0);
});
