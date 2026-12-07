import { expect, type Page, test } from "@playwright/test";
import { submitJob } from "./helpers";

const sessionOf = (id: string) => id.replace(/^e2e-seed-0*(\d+)$/, "e2e-seed-$1");
// Relies on the row's title and meta spans producing a whitespace-separated accessible name.
const jobButton = (page: import("@playwright/test").Page, id: string) => page.getByRole("button", { name: new RegExp(`^consult · ${sessionOf(id)}(\\s|$)`) });

test("deep links open a job and legacy view paths show the console", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-042");
  await expect(page.getByRole("heading", { name: "Job e2e-seed-042" })).toBeVisible();
  await expect(page.getByText("Seeded output 42")).toBeVisible();

  for (const path of ["/dashboard/board", "/dashboard/targets", "/dashboard/insights"]) {
    await page.goto(path);
    await expect(page.getByRole("heading", { level: 1, name: "Refract dashboard" })).toBeVisible();
    await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
    await expect(page.getByRole("navigation", { name: "Views" })).toHaveCount(0);
  }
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

test("a seeded job with steps shows the checklist above the transcript and a job without steps hides it", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-098");
  const detail = page.getByRole("region", { name: "Job detail" });
  await expect(detail.getByRole("heading", { name: "Job e2e-seed-098" })).toBeVisible();

  const checklist = detail.getByRole("region", { name: "Steps" });
  const transcript = detail.getByRole("region", { name: "Output transcript" });
  await expect(checklist).toBeVisible();
  await expect(transcript).toBeVisible();

  const checklistBox = await checklist.boundingBox();
  const transcriptBox = await transcript.boundingBox();
  expect(checklistBox).not.toBeNull();
  expect(transcriptBox).not.toBeNull();
  if (checklistBox && transcriptBox) {
    expect(checklistBox.y + checklistBox.height).toBeLessThanOrEqual(transcriptBox.y);
  }

  const items = checklist.getByRole("list", { name: "Steps" }).getByRole("listitem");
  await expect(items).toHaveCount(5);
  await expect(items.nth(0)).toHaveText("Done: Inspect current schema");
  await expect(items.nth(1)).toHaveText("In progress: Implement live checklist");
  await expect(items.nth(2)).toHaveText("Skipped: Skip optional benchmark");
  await expect(items.nth(3)).toHaveText("Failed: Check fallback route");
  await expect(items.nth(4)).toHaveText("Pending: Build dashboard bundle");

  const distinctIcons = await items.evaluateAll((nodes) => new Set(nodes.map((node) => node.querySelector("svg")?.innerHTML ?? "")).size);
  expect(distinctIcons).toBe(5);

  await page.goto("/dashboard/jobs/e2e-seed-042");
  await expect(page.getByRole("heading", { name: "Job e2e-seed-042" })).toBeVisible();
  await expect(page.getByText("Seeded output 42")).toBeVisible();
  await expect(page.getByRole("region", { name: "Steps" })).toHaveCount(0);
});

test("arriving and updating steps via server events do not shift a scrolled transcript", async ({ page }) => {
  await page.addInitScript(() => {
    const NativeEventSource = window.EventSource;
    const sources: EventSource[] = [];
    class TrackedEventSource extends NativeEventSource {
      constructor(url: string | URL, init?: EventSourceInit) {
        super(url, init);
        sources.push(this);
      }
    }
    window.EventSource = TrackedEventSource;
    (window as unknown as { __emitServerEvent?: (payload: unknown) => void }).__emitServerEvent = (payload: unknown) => {
      const event = new MessageEvent("message", { data: JSON.stringify(payload) });
      for (const source of sources) {
        source.onmessage?.(event);
      }
    };
  });

  const events = Array.from({ length: 80 }, (_, i) => message(i)).flat();
  await stubOutput(page, "e2e-seed-042", events, { terminal: false, released: 60 * 3 });

  let currentSteps: { title: string; status: string }[] | null = null;
  await page.route(detailRoute, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), state: "running", steps: currentSteps } });
  });

  await page.goto("/dashboard/jobs/e2e-seed-042");
  const transcript = page.getByRole("region", { name: "Output transcript" });
  await expect(transcript.getByText("message 59", { exact: true })).toBeInViewport();
  await expect(page.getByRole("region", { name: "Steps" })).toHaveCount(0);

  const scroller = await transcript.evaluateHandle((el) => {
    for (let node = el.parentElement; node; node = node.parentElement) {
      if (["auto", "scroll"].includes(getComputedStyle(node).overflowY) && node.scrollHeight > node.clientHeight) return node;
    }
    return document.scrollingElement as HTMLElement;
  });
  await expect.poll(() => scroller.evaluate((el) => (el as HTMLElement).scrollTop)).toBeGreaterThan(200);
  await scroller.evaluate((el) => {
    const node = el as HTMLElement;
    node.scrollTop = Math.floor(node.scrollTop / 2);
  });

  const visibleRowText = await transcript.evaluate((el) => {
    for (const item of el.querySelectorAll("li")) {
      const rect = item.getBoundingClientRect();
      if (rect.top >= 100 && rect.bottom <= window.innerHeight - 100) {
        return item.querySelector("p")?.textContent ?? null;
      }
    }
    return null;
  });
  expect(visibleRowText).not.toBeNull();
  const anchorRow = transcript.getByText(visibleRowText as string, { exact: true });
  await expect(anchorRow).toBeInViewport();
  const before = await anchorRow.boundingBox();
  expect(before).not.toBeNull();

  currentSteps = [
    { title: "Inspect current schema", status: "done" },
    { title: "Implement live checklist", status: "in_progress" },
    { title: "Skip optional benchmark", status: "skipped" },
    { title: "Check fallback route", status: "failed" },
    { title: "Build dashboard bundle", status: "pending" },
  ];
  await page.evaluate(() => (window as unknown as { __emitServerEvent?: (payload: unknown) => void }).__emitServerEvent?.({ job_id: "e2e-seed-042", kind: "steps" }));

  const checklist = page.getByRole("region", { name: "Steps" });
  await expect(checklist.getByRole("listitem")).toHaveCount(5);

  const afterArrival = await anchorRow.boundingBox();
  expect(afterArrival).not.toBeNull();
  if (before && afterArrival) {
    expect(Math.abs(afterArrival.y - before.y)).toBeLessThanOrEqual(1);
  }

  currentSteps = currentSteps.map((step, index) => (index === 1 ? { ...step, status: "done" } : index === 4 ? { ...step, status: "in_progress" } : step));
  await page.evaluate(() => (window as unknown as { __emitServerEvent?: (payload: unknown) => void }).__emitServerEvent?.({ job_id: "e2e-seed-042", kind: "steps" }));
  await expect(checklist.getByRole("listitem").nth(4)).toHaveText("In progress: Build dashboard bundle");

  const afterUpdate = await anchorRow.boundingBox();
  expect(afterUpdate).not.toBeNull();
  if (before && afterUpdate) {
    expect(Math.abs(afterUpdate.y - before.y)).toBeLessThanOrEqual(1);
  }
});
