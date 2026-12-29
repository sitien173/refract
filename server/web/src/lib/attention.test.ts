import { expect, it } from "vitest";
import type { OverviewActiveJob, SessionAsk } from "../api";
import { attentionItems } from "./attention";

const NOW = Date.parse("2026-12-28T10:00:00Z");
const at = (seconds: number) => new Date(NOW + seconds * 1000).toISOString();

const ask = (id: string, deadline: number, over: Partial<SessionAsk> = {}): SessionAsk => ({
  id,
  kind: "question",
  session_id: "s1",
  cwd: "/work/api",
  questions: [{ question: `Question ${id}?`, options: [] }],
  message: "",
  created_at: at(-60),
  deadline_at: at(deadline),
  ...over,
});

const job = (id: string, over: Partial<OverviewActiveJob> = {}): OverviewActiveJob => ({
  id,
  state: "running",
  agent: null,
  title: `Title ${id}`,
  profile: null,
  target: null,
  project_root: null,
  created_at: at(-600),
  started_at: at(-600),
  attempt_seq: 1,
  attempt_started_at: at(-600),
  timeout_s: 0,
  deadline_at: null,
  steps: null,
  pending_question: null,
  ...over,
});

it("returns nothing when no ask, question, or near timeout waits", () => {
  expect(attentionItems([], [job("a"), job("b", { timeout_s: 1000, deadline_at: at(201) })], NOW)).toEqual([]);
});

it("lists asks, job questions, and near timeouts with the nearest deadline first and no deadline last", () => {
  const items = attentionItems(
    [ask("late", 900), ask("soon", 30)],
    [
      job("open", { pending_question: { question_id: "q1", text: "Continue?", expires_at: null } }),
      job("asked", { title: null, pending_question: { question_id: "q2", text: "Which?", expires_at: at(120) } }),
      job("slow", { timeout_s: 1000, deadline_at: at(200) }),
    ],
    NOW,
  );
  expect(items.map((item) => [item.kind, item.title, item.href, item.deadlineAt])).toEqual([
    ["ask", "Question soon?", "/dashboard/", at(30)],
    ["question", "asked", "/dashboard/jobs/asked", at(120)],
    ["timeout", "Title slow", "/dashboard/jobs/slow", at(200)],
    ["ask", "Question late?", "/dashboard/", at(900)],
    ["question", "Title open", "/dashboard/jobs/open", null],
  ]);
});

it("counts a job with a question near its timeout twice, as Overview shows it, with distinct ids", () => {
  const items = attentionItems([], [job("a", { timeout_s: 1000, deadline_at: at(10), pending_question: { question_id: "q", text: "?" } })], NOW);
  expect(items.map((item) => item.kind)).toEqual(["timeout", "question"]);
  expect(new Set(items.map((item) => item.id)).size).toBe(2);
});

it("titles an ask without a question by its message or description", () => {
  const items = attentionItems(
    [ask("m", 1, { kind: "reply", questions: [], message: "Reply please" }), ask("d", 2, { kind: "permission", questions: [], description: "Run ls" })],
    [],
    NOW,
  );
  expect(items.map((item) => item.title)).toEqual(["Reply please", "Run ls"]);
});
