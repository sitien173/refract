import { randomUUID } from "node:crypto";
import { resolve } from "node:path";
import { type APIRequestContext, expect, type Page } from "@playwright/test";

const MCP_HEADERS = { accept: "application/json, text/event-stream", "content-type": "application/json" };
const PROTOCOL_VERSION = "2025-03-26";

function eventData(text: string) {
  const data = text
    .split("\n")
    .find((line) => line.startsWith("data: "))
    ?.slice(6);
  if (!data) throw new Error(`MCP response contained no event data: ${text}`);
  return JSON.parse(data) as { result: { content: { text: string }[] } };
}

/** Submits an advise job through the daemon's MCP endpoint and returns its id. */
export async function submitJob(request: APIRequestContext, prompt: string): Promise<string> {
  const initialized = await request.post("/mcp", {
    headers: MCP_HEADERS,
    data: {
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { protocolVersion: PROTOCOL_VERSION, capabilities: {}, clientInfo: { name: "playwright-e2e", version: "1.0" } },
    },
  });
  if (!initialized.ok()) throw new Error(`MCP initialize failed: ${initialized.status()}`);
  const sessionId = initialized.headers()["mcp-session-id"];
  if (!sessionId) throw new Error("MCP initialize returned no session id");
  const headers = { ...MCP_HEADERS, "mcp-session-id": sessionId, "mcp-protocol-version": PROTOCOL_VERSION };
  const ready = await request.post("/mcp", { headers, data: { jsonrpc: "2.0", method: "notifications/initialized" } });
  if (!ready.ok()) throw new Error(`MCP initialized notification failed: ${ready.status()}`);
  const submitted = await request.post("/mcp", {
    headers,
    data: {
      jsonrpc: "2.0",
      id: 2,
      method: "tools/call",
      params: {
        name: "submit",
        arguments: { path: resolve(process.cwd(), "../.."), agent: "advise", prompt, profile: "e2e", session: `playwright-${randomUUID()}`, fresh: true },
      },
    },
  });
  if (!submitted.ok()) throw new Error(`Job submission failed: ${submitted.status()}`);
  const text = eventData(await submitted.text()).result.content[0]?.text;
  if (!text) throw new Error("Job submission returned no result text");
  return (JSON.parse(text) as { job: { id: string } }).job.id;
}

export async function jobState(request: APIRequestContext, jobId: string): Promise<string> {
  const response = await request.get(`/dashboard/api/jobs/${encodeURIComponent(jobId)}`);
  return ((await response.json()) as { state: string }).state;
}

/**
 * Cancels a job that a test left active and waits for its end, so that it holds no slot of the next test. The checks
 * are soft: they fail the test, and they do not hide an earlier error when a `finally` block calls this.
 */
export async function cancelActiveJob(request: APIRequestContext, jobId: string): Promise<void> {
  const url = `/dashboard/api/jobs/${encodeURIComponent(jobId)}`;
  const current = await request.get(url);
  const { state } = (await current.json()) as { state?: string };
  if (state !== "running" && state !== "queued") return;
  // The server rejects a POST with no Origin header.
  const headers = { "X-Refract-Dashboard": "1", Origin: new URL(current.url()).origin };
  const cancelled = await request.post(`${url}/cancel`, { headers, data: {} });
  expect.soft(cancelled.status(), await cancelled.text()).toBe(200);
  await expect
    .configure({ soft: true })
    .poll(() => jobState(request, jobId), { timeout: 10_000 })
    .not.toMatch(/^(running|queued)$/);
}

/**
 * The "Job <id>" line of the job detail pane, which shows which job is open. The heading is the
 * job title; a job with no title and no agent has "Job <id>" as its heading instead.
 */
export function openedJob(page: Page, jobId: string) {
  return page.getByRole("region", { name: "Job detail" }).getByText(`Job ${jobId}`, { exact: true });
}

/** Title of a seeded job from server/tests/e2e/serve_seeded.py: its first prompt line. */
export const seededTitle = (jobId: string) => `Seeded dashboard job ${Number(jobId.replace(/^e2e-seed-/, ""))}`;
