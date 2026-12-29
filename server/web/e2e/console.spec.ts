import { expect, type Page, test } from "@playwright/test";
import { openedJob, seededTitle, submitJob } from "./helpers";

// A row's accessible name starts with the job title; the title and meta spans produce a whitespace-separated name.
const jobButton = (page: import("@playwright/test").Page, id: string) => page.getByRole("button", { name: new RegExp(`^${seededTitle(id)}(\\s|$)`) });

test("deep links open a job and unknown dashboard paths redirect to overview", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-042");
  await expect(page.getByRole("heading", { level: 2, name: "Seeded dashboard job 42" })).toBeVisible();
  await expect(openedJob(page, "e2e-seed-042")).toBeVisible();
  await expect(page.getByText("Seeded output 42")).toBeVisible();

  for (const path of ["/dashboard/board"]) {
    await page.goto(path);
    await expect(page).toHaveURL(/\/dashboard\/$/);
    await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
    await expect(page.getByRole("navigation", { name: "Views" })).toBeVisible();
  }
});

test("filters narrow the list and load more reveals the oldest seeded job", async ({ page }) => {
  await page.goto("/dashboard/jobs");
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();
  await expect(jobButton(page, "e2e-seed-000")).toHaveCount(0);

  await page.getByRole("button", { name: "Load more jobs" }).click();
  await expect(jobButton(page, "e2e-seed-000")).toBeVisible();
  await expect(page.getByRole("button", { name: "Load more jobs" })).toHaveCount(0);

  await expect(page.getByLabel("Search jobs")).toHaveCount(0);
  const searchInput = page.getByLabel("Search");
  await expect(searchInput).toHaveAttribute("placeholder", "Search ID, project, state, agent, target");
  await searchInput.fill("e2e-seed-05");
  await searchInput.press("Enter");
  await expect(page).toHaveURL(/[?&]q=e2e-seed-05/);
  await expect(jobButton(page, "e2e-seed-050")).toBeVisible();
  await expect(jobButton(page, "e2e-seed-100")).toHaveCount(0);

  await searchInput.fill("");
  await searchInput.press("Enter");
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
  await expect(openedJob(page, "e2e-seed-011")).toBeVisible();
  await expect(page).toHaveURL(/jobs\/e2e-seed-011\?tab=metadata/);

  await page.goBack();
  await expect(openedJob(page, "e2e-seed-010")).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");

  await page.goForward();
  await expect(openedJob(page, "e2e-seed-011")).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");

  await page.goto("/dashboard/jobs/e2e-seed-010?tab=prompt");
  await expect(page.getByRole("tabpanel", { name: "Prompt" })).toContainText("Seeded dashboard job 10");
});

test("the transcript loads to the end after a live job finishes", async ({ page, request }) => {
  const jobId = await submitJob(request, "E2E live transcript");
  await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
  await expect(openedJob(page, jobId)).toBeVisible();
  await expect(page.getByRole("region", { name: "Job detail" }).getByText("succeeded", { exact: true })).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole("region", { name: "Output transcript" })).toContainText("E2E backend completed", { timeout: 20_000 });
});

test("the job list and tabs work from the keyboard", async ({ page }) => {
  await page.goto("/dashboard/jobs");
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
  await page.goto("/dashboard/jobs");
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

  // Filters show their counts, and All is selected so every row stays visible.
  const filters = transcript.getByRole("group", { name: "Transcript filter" }).getByRole("button");
  await expect(filters).toHaveText(["All (3)", "Messages (2)", "Tools (1)", "Errors (0)", "Changes (0)"]);
  await expect(filters.first()).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByRole("button", { name: "Rendered", exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Raw", exact: true })).toHaveCount(0);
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

const longMessage = (n: number) => [
  { attempt: 1, kind: "assistant.message.started", entity_id: `lm${n}`, data: {} },
  {
    attempt: 1,
    kind: "assistant.text.delta",
    entity_id: `lm${n}`,
    data: { text: `long message ${n}\n\nLine two for row ${n}.\n\nLine three for row ${n}.\n\nLine four for row ${n}.` },
  },
  { attempt: 1, kind: "assistant.message.completed", entity_id: `lm${n}`, data: {} },
];

const mixedRowEvents = (index: number, tallTailStart: number): Record<string, unknown>[] => {
  if (index >= tallTailStart || index === 250 || index % 10 === 0) return longMessage(index);
  if (index % 3 === 0) {
    return [
      { attempt: 1, kind: "tool.started", entity_id: `t${index}`, data: { tool: "Read", input: { file_path: `src/file-${index}.ts` } } },
      { attempt: 1, kind: "tool.completed", entity_id: `t${index}`, data: { status: "completed", output: `tool output ${index}` } },
    ];
  }
  if (index % 3 === 1) return [{ attempt: 1, kind: "assistant.reasoning.delta", entity_id: `r${index}`, data: { text: `thinking ${index}` } }];
  return [{ attempt: 1, kind: "file.changed", data: { path: `src/changed-${index}.ts` } }];
};

test("a 500-row contained transcript lands at the bottom on Jump to latest, keeps expanded state, and supports find-in-page", async ({ page }) => {
  const BOTTOM_THRESHOLD_PX = 24;
  const topToolEvents = [
    { attempt: 1, kind: "tool.started", entity_id: "c0", data: { tool: "Bash", input: { command: "echo top" } } },
    { attempt: 1, kind: "tool.completed", entity_id: "c0", data: { status: "completed", output: "top tool output" } },
  ];
  const initialRows = 50;
  const appendedRows = 500;
  const tailRows = 5;
  const totalGenerated = initialRows + appendedRows + tailRows;
  const tallTailStart = initialRows + appendedRows - 25;
  const groups = Array.from({ length: totalGenerated }, (_, i) => mixedRowEvents(i, tallTailStart));
  const initialEventCount = topToolEvents.length + groups.slice(0, initialRows).flat().length;
  const appendedEventCount = groups.slice(initialRows, initialRows + appendedRows).flat().length;
  const tailEventCount = groups.slice(initialRows + appendedRows).flat().length;
  const events = [...topToolEvents, ...groups.flat()];
  const stub = await stubOutput(page, "e2e-seed-042", events, {
    terminal: false,
    released: initialEventCount,
  });
  await page.route(/\/dashboard\/api\/jobs\/e2e-seed-042(\?.*)?$/, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), state: "running" } });
  });

  await page.goto("/dashboard/jobs/e2e-seed-042");
  const transcript = page.getByRole("region", { name: "Output transcript" });
  const pill = page.getByRole("button", { name: "Jump to latest" });
  const rows = transcript.locator("ol > li");
  await expect(rows).toHaveCount(initialRows + 1);

  for (const rowLocator of [rows.first(), rows.nth(3)]) {
    const containment = await rowLocator.evaluate((el) => {
      const style = getComputedStyle(el);
      return {
        contentVisibility: style.contentVisibility,
        containIntrinsicWidth: style.containIntrinsicWidth,
        containIntrinsicHeight: style.containIntrinsicHeight,
      };
    });
    expect(containment.contentVisibility).toBe("auto");
    expect(containment.containIntrinsicWidth).toBe("auto none");
    expect(containment.containIntrinsicHeight).toMatch(/^auto \d+(\.\d+)?px$/);
  }

  const scroller = await transcript.evaluateHandle((el) => {
    for (let node = el.parentElement; node; node = node.parentElement) {
      if (["auto", "scroll"].includes(getComputedStyle(node).overflowY) && node.scrollHeight > node.clientHeight) return node;
    }
    return document.scrollingElement as HTMLElement;
  });
  const overshoot = () =>
    transcript.evaluate((section, el) => {
      const target = el as HTMLElement;
      const visibleBottom = target === document.scrollingElement ? window.innerHeight : target.getBoundingClientRect().bottom;
      return section.getBoundingClientRect().bottom - visibleBottom;
    }, scroller);
  const waitAnimationFrames = (count: number) =>
    page.evaluate(
      (frames) =>
        new Promise<void>((resolve) => {
          let left = frames;
          const step = () => (--left <= 0 ? resolve() : requestAnimationFrame(step));
          requestAnimationFrame(step);
        }),
      count,
    );

  await expect(rows.last()).toBeInViewport();
  await expect.poll(overshoot).toBeLessThanOrEqual(BOTTOM_THRESHOLD_PX);

  await scroller.evaluate((el) => {
    (el as HTMLElement).scrollTop = 0;
  });
  const topTool = transcript.getByRole("button", { name: /^Bash/ });
  await expect(topTool).toBeInViewport();
  await topTool.click();
  await expect(topTool).toHaveAttribute("aria-expanded", "true");
  await expect(transcript.getByText("top tool output")).toBeVisible();

  // Append 500 unrendered rows (ending in tall multi-line messages) while scrolled to the top.
  stub.release(appendedEventCount);
  await expect(rows).toHaveCount(initialRows + appendedRows + 1);
  await expect(pill).toBeVisible();
  expect(await scroller.evaluate((el) => (el as HTMLElement).scrollTop)).toBe(0);

  await pill.click();
  await expect(pill).toHaveCount(0);
  const jumpedIndex = initialRows + appendedRows - 1;
  await expect(transcript.getByText(`long message ${jumpedIndex}`, { exact: true })).toBeInViewport();
  await expect.poll(overshoot).toBeLessThanOrEqual(BOTTOM_THRESHOLD_PX);
  await waitAnimationFrames(10);
  expect(await overshoot()).toBeLessThanOrEqual(BOTTOM_THRESHOLD_PX);

  // Tail-following stays active after Jump to latest settles.
  stub.release(tailEventCount);
  await expect(rows).toHaveCount(totalGenerated + 1);
  await expect(transcript.getByText(`long message ${totalGenerated - 1}`, { exact: true })).toBeInViewport();
  await expect.poll(overshoot).toBeLessThanOrEqual(BOTTOM_THRESHOLD_PX);
  await expect(pill).toHaveCount(0);

  // Off-screen row in the middle remains findable by browser find-in-page.
  const match = await page.evaluate(() => {
    const find = (window as Window & { find?: (text: string, caseSensitive?: boolean, backwards?: boolean, wrapAround?: boolean) => boolean }).find;
    const found = find?.call(window, "long message 250", false, true, true) ?? false;
    return { found, selection: window.getSelection()?.toString() ?? "" };
  });
  expect(match.found).toBe(true);
  expect(match.selection).toBe("long message 250");

  // Expanded state on the top row survives jumping past 500+ off-screen rows and returning.
  await scroller.evaluate((el) => {
    (el as HTMLElement).scrollTop = 0;
  });
  await expect(topTool).toBeInViewport();
  await expect(topTool).toHaveAttribute("aria-expanded", "true");
  await expect(transcript.getByText("top tool output")).toBeVisible();

  // Off-screen rows stay reachable by keyboard focus across content-visibility boundaries.
  const lastTrigger = rows.last().getByRole("button", { name: /^Assistant/ });
  await lastTrigger.focus();
  await expect(lastTrigger).toBeFocused();
  await expect(transcript.getByText(`long message ${totalGenerated - 1}`, { exact: true })).toBeInViewport();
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
  await expect(detail.getByRole("heading", { level: 2, name: seededTitle("e2e-seed-098") })).toBeVisible();
  await expect(openedJob(page, "e2e-seed-098")).toBeVisible();

  const checklist = detail.getByRole("region", { name: "Steps" });
  const transcript = detail.getByRole("region", { name: "Output transcript" });
  await expect(checklist).toBeVisible();
  await expect(transcript).toBeVisible();

  const details = checklist.locator("details");
  const summary = checklist.locator("summary");
  await expect(details).not.toHaveAttribute("open", "");
  await expect(summary).toHaveText("Steps 1/5");
  await expect(checklist.getByRole("listitem")).toHaveCount(0);

  const checklistBox = await checklist.boundingBox();
  const transcriptBox = await transcript.boundingBox();
  expect(checklistBox).not.toBeNull();
  expect(transcriptBox).not.toBeNull();
  if (checklistBox && transcriptBox) {
    expect(checklistBox.y + checklistBox.height).toBeLessThanOrEqual(transcriptBox.y);
  }

  await summary.click();
  await expect(details).toHaveAttribute("open", "");

  const items = checklist.getByRole("list").getByRole("listitem");
  await expect(items).toHaveCount(5);
  await expect(items.nth(0)).toHaveText("Done: Inspect current schema");
  await expect(items.nth(1)).toHaveText("In progress: Implement live checklist");
  await expect(items.nth(2)).toHaveText("Skipped: Skip optional benchmark");
  await expect(items.nth(3)).toHaveText("Failed: Check fallback route");
  await expect(items.nth(4)).toHaveText("Pending: Build dashboard bundle");

  const distinctIcons = await items.evaluateAll((nodes) => new Set(nodes.map((node) => node.querySelector("svg")?.innerHTML ?? "")).size);
  expect(distinctIcons).toBe(5);

  await page.goto("/dashboard/jobs/e2e-seed-042");
  await expect(openedJob(page, "e2e-seed-042")).toBeVisible();
  await expect(page.getByText("Seeded output 42")).toBeVisible();
  await expect(page.getByRole("region", { name: "Steps" })).toHaveCount(0);
});

test("open steps keep the job title and the actions within reach in a short window", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 500 });
  await page.goto("/dashboard/jobs/e2e-seed-098");
  const detail = page.getByRole("region", { name: "Job detail" });
  await detail.getByRole("region", { name: "Steps" }).locator("summary").click();
  await expect(detail.getByRole("listitem").filter({ hasText: "Inspect current schema" })).toBeVisible();
  const title = detail.getByRole("heading", { level: 2, name: seededTitle("e2e-seed-098") });
  await title.scrollIntoViewIfNeeded();
  await expect(title).toBeInViewport();
  const action = detail.getByRole("button", { name: "Run again" });
  await action.scrollIntoViewIfNeeded();
  await expect(action).toBeInViewport();
});

test("arriving and updating steps via server events do not shift a scrolled transcript", async ({ page }) => {
  // The job detail header holds a summary line, so a taller viewport keeps a fully visible row inside the transcript margins below.
  await page.setViewportSize({ width: 1280, height: 800 });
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

  // Rows use an estimated height (content-visibility: auto) until they render, so let the layout settle first.
  await expect
    .poll(() =>
      scroller.evaluate(async (el) => {
        const node = el as HTMLElement;
        const height = node.scrollHeight;
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        return node.scrollHeight === height;
      }),
    )
    .toBe(true);

  // Pick a row inside the scroller's visible area; window coordinates include the area the scroller clips.
  const visibleRowText = await transcript.evaluate((el, scrollerElement) => {
    const box = (scrollerElement as HTMLElement).getBoundingClientRect();
    const margin = Math.min(100, Math.floor(box.height / 5));
    const top = Math.max(box.top, 0) + margin;
    const bottom = Math.min(box.bottom, window.innerHeight) - margin;
    for (const item of el.querySelectorAll("li")) {
      const rect = item.getBoundingClientRect();
      if (rect.top >= top && rect.bottom <= bottom) {
        return item.querySelector("p")?.textContent ?? null;
      }
    }
    return null;
  }, scroller);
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
  const summary = checklist.locator("summary");
  await expect(summary).toHaveText("Steps 1/5");
  await expect(checklist.locator("details")).not.toHaveAttribute("open", "");

  const afterArrival = await anchorRow.boundingBox();
  expect(afterArrival).not.toBeNull();
  if (before && afterArrival) {
    expect(Math.abs(afterArrival.y - before.y)).toBeLessThanOrEqual(1);
  }

  currentSteps = currentSteps.map((step, index) => (index === 1 ? { ...step, status: "done" } : index === 4 ? { ...step, status: "in_progress" } : step));
  await page.evaluate(() => (window as unknown as { __emitServerEvent?: (payload: unknown) => void }).__emitServerEvent?.({ job_id: "e2e-seed-042", kind: "steps" }));
  await expect(summary).toHaveText("Steps 2/5");

  const afterUpdate = await anchorRow.boundingBox();
  expect(afterUpdate).not.toBeNull();
  if (before && afterUpdate) {
    expect(Math.abs(afterUpdate.y - before.y)).toBeLessThanOrEqual(1);
  }

  await summary.click();
  await expect(checklist.getByRole("listitem").nth(4)).toHaveText("In progress: Build dashboard bundle");
});

test("groups worktrees under one repository, collapses removed worktrees, switches repo and project filters, and renders markdown without toggles", async ({ page }) => {
  const requestedUrls: string[] = [];
  await page.route(/\/dashboard\/api\/jobs(\?.*)?$/, async (route) => {
    const url = route.request().url();
    if (route.request().method() !== "GET") {
      await route.continue();
      return;
    }
    requestedUrls.push(url);
    await route.fulfill({
      json: {
        jobs: [
          {
            id: "j-gone",
            state: "failed",
            project_id: "p-gone",
            project_root: "/work/refract/.claude/worktrees/wt-gone",
            repo_root: "/work/refract",
            branch: "",
            removed: true,
            agent: "consult",
            profile: "base",
            target: "e2e",
            session: "gone-s",
            from_job: "",
            failure_kind: "timeout",
            created_at: "2026-12-08T10:03:00Z",
            updated_at: "2026-12-08T10:03:00Z",
          },
          {
            id: "j-feat",
            state: "running",
            project_id: "p-feat",
            project_root: "/work/refract/.claude/worktrees/wt-feat",
            repo_root: "/work/refract",
            branch: "feat/dashboard",
            removed: false,
            agent: "worker-implement",
            profile: "base",
            target: "e2e",
            session: "feat-s",
            from_job: "",
            failure_kind: null,
            created_at: "2026-12-08T10:02:00Z",
            updated_at: "2026-12-08T10:02:00Z",
          },
          {
            id: "j-main",
            state: "succeeded",
            project_id: "p-main",
            project_root: "/work/refract",
            repo_root: "/work/refract",
            branch: "main",
            removed: false,
            agent: "code-review",
            profile: "base",
            target: "e2e",
            session: "main-s",
            from_job: "",
            failure_kind: null,
            created_at: "2026-12-08T10:01:00Z",
            updated_at: "2026-12-08T10:01:00Z",
          },
        ],
        next_cursor: null,
        options: {
          states: ["failed", "running", "succeeded"],
          projects: [
            { id: "p-main", root: "/work/refract" },
            { id: "p-feat", root: "/work/refract/.claude/worktrees/wt-feat" },
            { id: "p-gone", root: "/work/refract/.claude/worktrees/wt-gone" },
          ],
          repos: [
            {
              root: "/work/refract",
              worktrees: [
                { project_id: "p-main", root: "/work/refract", branch: "main", removed: false },
                { project_id: "p-feat", root: "/work/refract/.claude/worktrees/wt-feat", branch: "feat/dashboard", removed: false },
                { project_id: "p-gone", root: "/work/refract/.claude/worktrees/wt-gone", branch: "", removed: true },
              ],
            },
          ],
          agents: ["code-review", "consult", "worker-implement"],
          targets: ["e2e"],
        },
      },
    });
  });

  await page.goto("/dashboard/jobs/e2e-seed-010");
  const nav = page.getByRole("navigation", { name: "Jobs" });
  const repoDetails = nav.locator(":scope > details");
  await expect(repoDetails).toHaveCount(1);
  await expect(repoDetails.locator(":scope > summary")).toContainText("refract");
  await expect(repoDetails.locator(":scope > summary")).toContainText("3 loaded");

  const wtDetails = repoDetails.locator(":scope > div > details");
  await expect(wtDetails).toHaveCount(3);
  await expect(wtDetails.nth(0)).toHaveAttribute("open", "");
  await expect(wtDetails.nth(0).locator("summary")).toContainText("main");
  await expect(wtDetails.nth(1)).toHaveAttribute("open", "");
  await expect(wtDetails.nth(1).locator("summary")).toContainText("feat/dashboard");
  await expect(wtDetails.nth(2)).not.toHaveAttribute("open", "");
  await expect(wtDetails.nth(2).locator("summary")).toContainText("wt-gone");
  await expect(wtDetails.nth(2).locator("summary")).toContainText("Removed");

  // Selecting a repository sends repo without project; selecting a worktree sends project without repo.
  requestedUrls.length = 0;
  await page.getByRole("combobox", { name: "Filter by repository" }).click();
  await page.getByRole("option", { name: "/work/refract" }).click();
  await expect(page).toHaveURL(/[?&]repo=%2Fwork%2Frefract/);
  await expect(page).not.toHaveURL(/[?&]project=/);
  await expect.poll(() => requestedUrls.some((u) => u.includes("repo=%2Fwork%2Frefract") && !u.includes("project="))).toBe(true);

  requestedUrls.length = 0;
  await page.getByRole("combobox", { name: "Filter by repository" }).click();
  await page.getByRole("option", { name: "feat/dashboard" }).click();
  await expect(page).toHaveURL(/[?&]project=p-feat/);
  await expect(page).not.toHaveURL(/[?&]repo=/);
  await expect.poll(() => requestedUrls.some((u) => u.includes("project=p-feat") && !u.includes("repo="))).toBe(true);

  // Prompt and Result tabs render without Rendered or Raw buttons.
  for (const tabName of ["Prompt", "Result"]) {
    await page.getByRole("tab", { name: tabName }).click();
    await expect(page.getByRole("button", { name: "Rendered" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Raw" })).toHaveCount(0);
  }
});

test("keeps the Jobs page in a fixed 1280x800 frame where only panel content scrolls", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });

  const events = Array.from({ length: 80 }, (_, i) => message(i)).flat();
  const stub = await stubOutput(page, "e2e-seed-042", events, { terminal: false, released: 60 * 3 });
  const longPrompt = Array.from({ length: 60 }, (_, i) => `Prompt paragraph ${i}: ${"detail ".repeat(18)}`).join("\n\n");
  await page.route(detailRoute, async (route) => {
    const response = await route.fetch();
    await route.fulfill({
      response,
      json: {
        ...(await response.json()),
        state: "running",
        prompt: longPrompt,
        steps: [
          { title: "Step one", status: "done" },
          { title: "Step two", status: "in_progress" },
        ],
      },
    });
  });

  await page.goto("/dashboard/jobs/e2e-seed-042");
  await page.getByRole("button", { name: "Load more jobs" }).click();
  await expect(jobButton(page, "e2e-seed-000")).toBeAttached();

  const detail = page.getByRole("region", { name: "Job detail" });
  const header = detail.locator('[data-slot="job-detail-header"]');
  const tabList = detail.getByRole("tablist", { name: "Job sections" });
  const transcriptPanel = detail.getByRole("tabpanel", { name: "Transcript" });
  const transcript = detail.getByRole("region", { name: "Output transcript" });

  await expect(transcript.getByText("message 59", { exact: true })).toBeInViewport();
  await expect(detail.getByRole("region", { name: "Steps" }).locator("summary")).toHaveText("Steps 1/2");

  // Neither the document nor the console shell scrolls at 1280x800 even with 100+ jobs and a long transcript.
  const frameMetrics = await page.evaluate(() => {
    const shell = document.querySelector("#root > div") as HTMLElement | null;
    return {
      docScrollHeight: document.scrollingElement?.scrollHeight ?? 0,
      innerHeight: window.innerHeight,
      shellScrollHeight: shell?.scrollHeight ?? 0,
      shellClientHeight: shell?.clientHeight ?? 0,
    };
  });
  expect(frameMetrics.docScrollHeight).toBeLessThanOrEqual(frameMetrics.innerHeight);
  expect(frameMetrics.shellScrollHeight).toBeLessThanOrEqual(frameMetrics.shellClientHeight);

  const headerBefore = await header.boundingBox();
  const tabListBefore = await tabList.boundingBox();
  const detailBox = await detail.boundingBox();
  expect(headerBefore).not.toBeNull();
  expect(tabListBefore).not.toBeNull();
  expect(detailBox).not.toBeNull();

  // Scrolling the transcript tab content leaves the header and tab list fixed in place.
  const transcriptOverflow = await transcriptPanel.evaluate((el) => ({ scrollHeight: el.scrollHeight, clientHeight: el.clientHeight }));
  expect(transcriptOverflow.scrollHeight).toBeGreaterThan(transcriptOverflow.clientHeight);
  await transcriptPanel.evaluate((el) => {
    el.scrollTop = 0;
  });
  await expect(transcript.getByText("message 0", { exact: true })).toBeInViewport();

  const headerAfterTranscriptScroll = await header.boundingBox();
  const tabListAfterTranscriptScroll = await tabList.boundingBox();
  expect(headerAfterTranscriptScroll?.y).toBe(headerBefore?.y);
  expect(tabListAfterTranscriptScroll?.y).toBe(tabListBefore?.y);

  // New events while scrolled up show "Jump to latest" positioned inside the detail panel.
  stub.release(3 * 5);
  const pill = page.getByRole("button", { name: "Jump to latest" });
  await expect(pill).toBeVisible();
  const pillBox = await pill.boundingBox();
  expect(pillBox).not.toBeNull();
  if (pillBox && detailBox) {
    expect(pillBox.x).toBeGreaterThanOrEqual(detailBox.x);
    expect(pillBox.x + pillBox.width).toBeLessThanOrEqual(detailBox.x + detailBox.width);
    expect(pillBox.y).toBeGreaterThanOrEqual(detailBox.y);
    expect(pillBox.y + pillBox.height).toBeLessThanOrEqual(detailBox.y + detailBox.height);
  }
  await pill.click();
  await expect(pill).toHaveCount(0);
  await expect(transcript.getByText("message 64", { exact: true })).toBeInViewport();

  // Job list scrolls on its own without scrolling the document or moving the detail header.
  const listNav = page.getByRole("navigation", { name: "Jobs" });
  const listMetrics = await listNav.evaluate((nav) => {
    const panel = nav.parentElement as HTMLElement;
    panel.scrollTop = 400;
    return {
      scrollHeight: panel.scrollHeight,
      clientHeight: panel.clientHeight,
      scrollTop: panel.scrollTop,
      docScrollTop: document.scrollingElement?.scrollTop ?? 0,
    };
  });
  expect(listMetrics.scrollHeight).toBeGreaterThan(listMetrics.clientHeight);
  expect(listMetrics.scrollTop).toBeGreaterThan(0);
  expect(listMetrics.docScrollTop).toBe(0);
  expect((await header.boundingBox())?.y).toBe(headerBefore?.y);

  // Transcript preserves its scroll position across tab switches; non-transcript tabs are keyboard-scrollable and reset to top.
  await transcriptPanel.evaluate((el) => {
    el.scrollTop = 300;
  });
  const savedScrollTop = await transcriptPanel.evaluate((el) => el.scrollTop);
  expect(savedScrollTop).toBeGreaterThan(0);

  await detail.getByRole("tab", { name: "Prompt" }).click();
  const promptPanel = detail.getByRole("tabpanel", { name: "Prompt" });
  await expect(promptPanel).toBeVisible();
  await promptPanel.focus();
  await expect(promptPanel).toBeFocused();
  await page.keyboard.press("PageDown");
  await expect.poll(() => promptPanel.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);

  await detail.getByRole("tab", { name: "Result" }).click();
  await detail.getByRole("tab", { name: "Prompt" }).click();
  await expect.poll(() => detail.getByRole("tabpanel", { name: "Prompt" }).evaluate((el) => el.scrollTop)).toBe(0);

  await detail.getByRole("tab", { name: "Transcript" }).click();
  await expect.poll(() => transcriptPanel.evaluate((el) => el.scrollTop)).toBe(savedScrollTop);

  // On a short viewport with wrapped filters, the panel group keeps its minimum height and the console shell scrolls instead of clipping.
  await page.setViewportSize({ width: 800, height: 420 });
  const shortMetrics = await page.evaluate(() => {
    const shell = document.querySelector("#root > div") as HTMLElement | null;
    const panelGroup = document.querySelector("[data-panel-group]") as HTMLElement | null;
    return {
      panelHeight: panelGroup?.getBoundingClientRect().height ?? 0,
      shellScrollHeight: shell?.scrollHeight ?? 0,
      shellClientHeight: shell?.clientHeight ?? 0,
    };
  });
  expect(shortMetrics.panelHeight).toBeGreaterThanOrEqual(320);
  expect(shortMetrics.shellScrollHeight).toBeGreaterThan(shortMetrics.shellClientHeight);
});

test("visibility switches persist in the URL across reload and reveal dismissed jobs and removed worktrees", async ({ page }) => {
  await page.route(/\/dashboard\/api\/jobs(\?.*)?$/, async (route) => {
    if (route.request().method() !== "GET") {
      await route.continue();
      return;
    }
    const params = new URL(route.request().url()).searchParams;
    const showDismissed = params.get("show_dismissed") === "1";
    const showRemoved = params.get("show_removed") === "1";

    const jobs = [
      {
        id: "j-main",
        state: "succeeded",
        project_id: "p-main",
        project_root: "/work/refract",
        repo_root: "/work/refract",
        branch: "main",
        removed: false,
        dismissed: false,
        agent: "code-review",
        profile: "base",
        target: "e2e",
        session: "main-s",
        from_job: "",
        failure_kind: null,
        created_at: "2026-12-08T10:01:00Z",
        updated_at: "2026-12-08T10:01:00Z",
      },
      ...(showDismissed
        ? [
            {
              id: "j-dismissed",
              state: "failed",
              project_id: "p-main",
              project_root: "/work/refract",
              repo_root: "/work/refract",
              branch: "main",
              removed: false,
              dismissed: true,
              agent: "consult",
              profile: "base",
              target: "e2e",
              session: "dismissed-s",
              from_job: "",
              failure_kind: "timeout",
              created_at: "2026-12-08T10:02:00Z",
              updated_at: "2026-12-08T10:02:00Z",
            },
          ]
        : []),
      ...(showRemoved
        ? [
            {
              id: "j-gone",
              state: "failed",
              project_id: "p-gone",
              project_root: "/work/refract/.claude/worktrees/wt-gone",
              repo_root: "/work/refract",
              branch: "",
              removed: true,
              dismissed: false,
              agent: "consult",
              profile: "base",
              target: "e2e",
              session: "gone-s",
              from_job: "",
              failure_kind: "timeout",
              created_at: "2026-12-08T10:03:00Z",
              updated_at: "2026-12-08T10:03:00Z",
            },
          ]
        : []),
    ];

    const worktrees = [
      { project_id: "p-main", root: "/work/refract", branch: "main", removed: false },
      ...(showRemoved ? [{ project_id: "p-gone", root: "/work/refract/.claude/worktrees/wt-gone", branch: "", removed: true }] : []),
    ];

    await route.fulfill({
      json: {
        jobs,
        next_cursor: null,
        options: {
          states: ["failed", "succeeded"],
          projects: worktrees.map((w) => ({ id: w.project_id, root: w.root })),
          repos: [{ root: "/work/refract", worktrees }],
          agents: ["code-review", "consult"],
          targets: ["e2e"],
        },
      },
    });
  });

  await page.route(/\/dashboard\/api\/jobs\/j-dismissed(\?.*)?$/, async (route) => {
    await route.fulfill({
      json: {
        id: "j-dismissed",
        state: "failed",
        project_id: "p-main",
        project_root: "/work/refract",
        repo_root: "/work/refract",
        branch: "main",
        removed: false,
        dismissed: true,
        agent: "consult",
        profile: "base",
        target: "e2e",
        session: "dismissed-s",
        from_job: "",
        failure_kind: "timeout",
        created_at: "2026-12-08T10:02:00Z",
        updated_at: "2026-12-08T10:02:00Z",
        started_at: "2026-12-08T10:02:00Z",
        finished_at: "2026-12-08T10:02:05Z",
        prompt: "Dismissed prompt",
        result: { text: null, error: "timed out", failure_kind: "timeout", model: null, duration_ms: 5000, tokens: {} },
        pending_question: null,
      },
    });
  });

  await page.goto("/dashboard/jobs");
  const dismissedSwitch = page.getByRole("switch", { name: "Show dismissed" });
  const removedSwitch = page.getByRole("switch", { name: "Show removed worktrees" });
  const nav = page.getByRole("navigation", { name: "Jobs" });

  await expect(dismissedSwitch).not.toBeChecked();
  await expect(removedSwitch).not.toBeChecked();
  await expect(nav.getByRole("button", { name: /j-main/ })).toBeVisible();
  await expect(nav.getByRole("button", { name: /j-dismis/ })).toHaveCount(0);
  await expect(nav.locator("summary", { hasText: "wt-gone" })).toHaveCount(0);

  await dismissedSwitch.click();
  await expect(page).toHaveURL(/[?&]show_dismissed=1/);
  await expect(dismissedSwitch).toBeChecked();
  await expect(nav.getByRole("button", { name: /j-dismis/ })).toBeVisible();

  await removedSwitch.click();
  await expect(page).toHaveURL(/[?&]show_removed=1/);
  await expect(removedSwitch).toBeChecked();
  await expect(nav.locator("summary", { hasText: "wt-gone" })).toBeVisible();

  await page.getByRole("combobox", { name: "Filter by repository" }).click();
  await expect(page.getByRole("option", { name: "wt-gone (Removed)" })).toBeVisible();
  await page.keyboard.press("Escape");

  await page.reload();
  await expect(page).toHaveURL(/[?&]show_dismissed=1/);
  await expect(page).toHaveURL(/[?&]show_removed=1/);
  await expect(dismissedSwitch).toBeChecked();
  await expect(removedSwitch).toBeChecked();
  await expect(nav.getByRole("button", { name: /j-dismis/ })).toBeVisible();
  await expect(nav.locator("summary", { hasText: "wt-gone" })).toBeVisible();

  await nav.getByRole("button", { name: /j-dismis/ }).click();
  await expect(openedJob(page, "j-dismissed")).toBeVisible();

  await dismissedSwitch.click();
  await expect(page).toHaveURL(/\/dashboard\/jobs\?show_removed=1$/);
  await expect(page.getByText("Select a job to view its details.")).toBeVisible();
});

test("a job row is 52 px high and the split starts at 768 px", async ({ page }) => {
  const handle = page.getByRole("separator", { name: "Resize job list and detail" });
  await page.setViewportSize({ width: 800, height: 700 });
  await page.goto("/dashboard/jobs");
  const row = jobButton(page, "e2e-seed-100");
  await expect(row).toBeVisible();
  expect((await row.boundingBox())?.height).toBe(52);
  await expect(handle).toBeVisible();

  await page.setViewportSize({ width: 760, height: 700 });
  await expect(row).toBeVisible();
  await expect(handle).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Job detail" })).toHaveCount(0);
});

test("a dragged split size stays after a reload", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/dashboard/jobs");
  const handle = page.getByRole("separator", { name: "Resize job list and detail" });
  await expect(handle).toBeVisible();
  const before = Number(await handle.getAttribute("aria-valuenow"));
  const box = await handle.boundingBox();
  if (!box) throw new Error("the separator has no box");
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + 160, box.y + box.height / 2, { steps: 5 });
  await page.mouse.up();
  await expect.poll(async () => Number(await handle.getAttribute("aria-valuenow"))).toBeGreaterThan(before + 5);
  const dragged = await handle.getAttribute("aria-valuenow");
  // The library writes the layout after a short delay, so wait for the dragged size.
  const savedSize = () =>
    page.evaluate(() => {
      const saved = JSON.parse(localStorage.getItem("react-resizable-panels:refract-console-split") ?? "{}") as Record<string, { layout: number[] }>;
      return String(Math.round(Object.values(saved)[0]?.layout[0] ?? 0));
    });
  await expect.poll(savedSize).toBe(dragged);

  await page.reload();
  await expect(handle).toHaveAttribute("aria-valuenow", dragged ?? "");
});
