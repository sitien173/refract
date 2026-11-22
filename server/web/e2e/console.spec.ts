import { expect, type Page, test } from "@playwright/test";
import { submitJob } from "./helpers";

const sessionOf = (id: string) => id.replace(/^e2e-seed-0*(\d+)$/, "e2e-seed-$1");
// Relies on the row's title and meta spans producing a whitespace-separated accessible name.
const jobButton = (page: import("@playwright/test").Page, id: string) => page.getByRole("button", { name: new RegExp(`^consult · ${sessionOf(id)}(\\s|$)`) });

test("deep links open a job and the targets view", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-042");
  await expect(page.getByRole("heading", { name: "Job e2e-seed-042" })).toBeVisible();
  await expect(page.getByText("Seeded output 42")).toBeVisible();

  await page.goto("/dashboard/targets");
  await expect(page.getByRole("heading", { name: "Targets", level: 2 })).toBeVisible();
  await expect(page.getByRole("heading", { name: "e2e-next", level: 3 })).toBeVisible();
});

test("filters narrow the list and load more reveals the oldest seeded job", async ({ page }) => {
  await page.goto("/dashboard/");
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();
  await expect(jobButton(page, "e2e-seed-000")).toHaveCount(0);

  await page.getByRole("button", { name: "Load more jobs" }).click();
  await expect(jobButton(page, "e2e-seed-000")).toBeVisible();
  await expect(page.getByRole("button", { name: "Load more jobs" })).toHaveCount(0);

  await page.getByLabel("Search jobs").fill("e2e-seed-05");
  await page.getByLabel("Search jobs").press("Enter");
  await expect(page).toHaveURL(/[?&]q=e2e-seed-05/);
  await expect(jobButton(page, "e2e-seed-050")).toBeVisible();
  await expect(jobButton(page, "e2e-seed-100")).toHaveCount(0);

  await page.getByLabel("Search jobs").fill("");
  await page.getByLabel("Search jobs").press("Enter");
  await expect(page).not.toHaveURL(/[?&]q=/);
  await page.getByRole("combobox", { name: "Filter by state" }).click();
  await page.getByRole("option", { name: "succeeded" }).click();
  await expect(page).toHaveURL(/[?&]state=succeeded/);
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();
});

test("tabs follow the tab query parameter through back and forward", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-010");
  const transcript = page.getByRole("tab", { name: "Transcript" });
  await expect(transcript).toHaveAttribute("aria-selected", "true");

  await page.getByRole("tab", { name: "Result" }).click();
  await expect(page).toHaveURL(/[?&]tab=result/);
  await expect(page.getByRole("tabpanel", { name: "Result" })).toContainText("Seeded result 10");

  await page.getByRole("tab", { name: "Metadata" }).click();
  await expect(page).toHaveURL(/[?&]tab=metadata/);
  await expect(page.getByRole("tabpanel", { name: "Metadata" })).toContainText("e2e-project");

  await jobButton(page, "e2e-seed-011").click();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-011" })).toBeVisible();
  await expect(page).toHaveURL(/jobs\/e2e-seed-011\?tab=metadata/);

  await page.goBack();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-010" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");

  await page.goForward();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-011" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");

  await page.goto("/dashboard/jobs/e2e-seed-010?tab=prompt");
  await expect(page.getByRole("tabpanel", { name: "Prompt" })).toContainText("Seeded dashboard job 10");
});

test("the transcript loads to the end after a live job finishes", async ({ page, request }) => {
  const jobId = await submitJob(request, "E2E live transcript");
  await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
  await expect(page.getByRole("heading", { name: `Job ${jobId}` })).toBeVisible();
  await expect(page.getByRole("region", { name: "Job detail" }).getByText("succeeded", { exact: true })).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole("region", { name: "Output transcript" })).toContainText("E2E backend completed", { timeout: 20_000 });
});

test("the job list and tabs work from the keyboard", async ({ page }) => {
  await page.goto("/dashboard/");
  const first = jobButton(page, "e2e-seed-100");
  await expect(first).toBeVisible();
  await first.focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/jobs\/e2e-seed-100$/);
  await expect(first).toHaveAttribute("aria-current", "page");

  await page.keyboard.press("Tab");
  await expect(jobButton(page, "e2e-seed-099")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/jobs\/e2e-seed-099$/);

  const transcript = page.getByRole("tab", { name: "Transcript" });
  const prompt = page.getByRole("tab", { name: "Prompt" });
  await transcript.focus();
  await page.keyboard.press("ArrowRight");
  await expect(prompt).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(prompt).toHaveAttribute("aria-selected", "true");
  await expect(page).toHaveURL(/[?&]tab=prompt/);
  await expect(page.getByRole("tabpanel", { name: "Prompt" })).toContainText("Seeded dashboard job 99");
});

test("the split pane resizes with the keyboard", async ({ page }) => {
  await page.goto("/dashboard/");
  const handle = page.getByRole("separator", { name: "Resize job list and detail" });
  await expect(handle).toBeVisible();
  const before = Number(await handle.getAttribute("aria-valuenow"));
  await handle.focus();
  await page.keyboard.press("ArrowRight");
  await expect.poll(async () => Number(await handle.getAttribute("aria-valuenow"))).toBeGreaterThan(before);
  const widened = Number(await handle.getAttribute("aria-valuenow"));
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect.poll(async () => Number(await handle.getAttribute("aria-valuenow"))).toBeLessThan(widened);
});

type Stub = { release: (count: number) => void };

/** Serves a fixed event list for one job; `release` makes more of it visible to the next poll. */
async function stubOutput(page: Page, jobId: string, events: Record<string, unknown>[], { terminal, released }: { terminal: boolean; released: number }): Promise<Stub> {
  let visible = released;
  await page.route(new RegExp(`/dashboard/api/jobs/${jobId}/output\\?after=(\\d+)`), async (route) => {
    const after = Number(new URL(route.request().url()).searchParams.get("after"));
    const slice = events.slice(after, visible);
    await route.fulfill({
      json: {
        events: slice,
        next: after + slice.length,
        has_more: false,
        available: true,
        state: terminal && visible >= events.length ? "succeeded" : "running",
        terminal: terminal && visible >= events.length,
      },
    });
  });
  return { release: (count) => (visible += count) };
}

const message = (n: number) => [
  { attempt: 1, kind: "assistant.message.started", entity_id: `m${n}`, data: {} },
  { attempt: 1, kind: "assistant.text.delta", entity_id: `m${n}`, data: { text: `message ${n}` } },
  { attempt: 1, kind: "assistant.message.completed", entity_id: `m${n}`, data: {} },
];

test("transcript rows expand and collapse individually and all at once", async ({ page }) => {
  const events = [
    { attempt: 1, kind: "assistant.reasoning.delta", entity_id: "t", data: { text: "weighing options" } },
    { attempt: 1, kind: "tool.started", entity_id: "c1", data: { tool: "Bash", input: { command: "echo hi" } } },
    { attempt: 1, kind: "tool.completed", entity_id: "c1", data: { status: "completed", output: "tool says hi" } },
    ...message(1),
  ];
  await stubOutput(page, "e2e-seed-042", events, { terminal: true, released: events.length });
  await page.goto("/dashboard/jobs/e2e-seed-042");
  const transcript = page.getByRole("region", { name: "Output transcript" });
  const thinking = transcript.getByRole("button", { name: /^Thinking/ });
  const tool = transcript.getByRole("button", { name: /^Bash/ });
  await expect(transcript.getByText("message 1")).toBeVisible();
  await expect(thinking).toHaveAttribute("aria-expanded", "false");
  await expect(tool).toHaveAttribute("aria-expanded", "false");

  await tool.click();
  await expect(tool).toHaveAttribute("aria-expanded", "true");
  await expect(transcript.getByText("tool says hi")).toBeVisible();

  await tool.focus();
  await page.keyboard.press("Enter");
  await expect(tool).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Space");
  await expect(tool).toHaveAttribute("aria-expanded", "true");

  await transcript.getByRole("button", { name: "Expand all" }).click();
  await expect(thinking).toHaveAttribute("aria-expanded", "true");
  await expect(transcript.getByText("weighing options")).toBeVisible();

  await transcript.getByRole("button", { name: "Collapse all" }).click();
  await expect(thinking).toHaveAttribute("aria-expanded", "false");
  await expect(tool).toHaveAttribute("aria-expanded", "false");

  await transcript.getByRole("button", { name: "Tools" }).click();
  await expect(transcript.getByText("message 1")).toHaveCount(0);
  await expect(tool).toBeVisible();
});

test("scrolling up stops following and Jump to latest resumes it", async ({ page }) => {
  const events = Array.from({ length: 80 }, (_, i) => message(i)).flat();
  const stub = await stubOutput(page, "e2e-seed-042", events, { terminal: false, released: 60 * 3 });
  // The seeded job is finished, which opens at the top; present it as running so the transcript follows the end.
  await page.route(/\/dashboard\/api\/jobs\/e2e-seed-042(\?.*)?$/, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), state: "running" } });
  });
  await page.goto("/dashboard/jobs/e2e-seed-042");
  const transcript = page.getByRole("region", { name: "Output transcript" });
  const pill = page.getByRole("button", { name: "Jump to latest" });
  await expect(transcript.getByText("message 59")).toBeInViewport();
  await expect(pill).toHaveCount(0);

  const scroller = await transcript.evaluateHandle((el) => {
    for (let node = el.parentElement; node; node = node.parentElement) {
      if (["auto", "scroll"].includes(getComputedStyle(node).overflowY) && node.scrollHeight > node.clientHeight) return node;
    }
    return document.scrollingElement as HTMLElement;
  });
  const scrollTop = () => scroller.evaluate((el) => (el as HTMLElement).scrollTop);
  await scroller.evaluate((el) => {
    (el as HTMLElement).scrollTop = 0;
  });
  await expect(transcript.getByText("message 0", { exact: true })).toBeInViewport();

  stub.release(3 * 5);
  await expect(pill).toBeVisible();
  expect(await scrollTop()).toBe(0);
  await expect(transcript.getByText("message 64")).toBeAttached();
  expect(await scrollTop()).toBe(0);

  await expect(transcript.getByRole("status")).toHaveText("New events below");
  await pill.focus();
  await page.keyboard.press("Enter");
  await expect(pill).toHaveCount(0);
  await expect(transcript.getByText("message 64")).toBeInViewport();

  stub.release(3 * 5);
  await expect(transcript.getByText("message 69")).toBeInViewport();
  await expect(pill).toHaveCount(0);
});

const detailRoute = /\/dashboard\/api\/jobs\/e2e-seed-042(\?.*)?$/;

test("a running job shows the progress strip with a shimmer that stops under reduced motion", async ({ page }) => {
  const events = [{ attempt: 1, kind: "tool.started", entity_id: "c1", data: { tool: "Bash", input: { command: "pnpm test" } } }];
  await stubOutput(page, "e2e-seed-042", events, { terminal: false, released: events.length });
  await page.route(detailRoute, async (route) => {
    const response = await route.fetch();
    const started_at = new Date(Date.now() - 5000).toISOString();
    await route.fulfill({ response, json: { ...(await response.json()), state: "running", started_at, finished_at: null, timeout_s: 600 } });
  });
  await page.goto("/dashboard/jobs/e2e-seed-042");
  const strip = page.getByRole("region", { name: "Job progress" });
  await expect(strip).toContainText("Running Bash: pnpm test");
  await expect(strip.getByRole("progressbar", { name: "Elapsed against timeout" })).toBeVisible();
  const shimmer = strip.locator("[data-shimmer] [data-slot='progress-indicator']");
  await expect(shimmer).toBeVisible();
  await expect(shimmer).toHaveCSS("animation-name", "progress-sweep");

  await page.emulateMedia({ reducedMotion: "reduce" });
  await expect(shimmer).toHaveCSS("animation-name", "none");
});

test("a finished job shows final values without a shimmer", async ({ page }) => {
  const events = [
    { attempt: 1, kind: "tool.started", entity_id: "c1", data: { tool: "Bash" } },
    { attempt: 1, kind: "tool.completed", entity_id: "c1", data: { status: "completed" } },
    ...message(1),
  ];
  await stubOutput(page, "e2e-seed-042", events, { terminal: true, released: events.length });
  await page.route(detailRoute, async (route) => {
    const response = await route.fetch();
    await route.fulfill({
      response,
      json: { ...(await response.json()), state: "succeeded", started_at: "2026-01-01T00:00:00Z", finished_at: "2026-01-01T00:01:15Z", timeout_s: 600 },
    });
  });
  await page.goto("/dashboard/jobs/e2e-seed-042");
  const strip = page.getByRole("region", { name: "Job progress" });
  await expect(strip).toContainText("1m 15s");
  await expect(strip.getByText("Tools").locator("xpath=following-sibling::dd")).toHaveText("1");
  await expect(page.getByRole("region", { name: "Output transcript" }).getByText("message 1")).toBeVisible();
  await expect(strip.locator("[data-shimmer]")).toHaveCount(0);
  await expect(strip.getByText(/Running/)).toHaveCount(0);
});
