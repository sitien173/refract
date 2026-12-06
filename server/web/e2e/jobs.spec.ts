import { expect, type Page, test } from "@playwright/test";
import { submitJob } from "./helpers";

const sessionOf = (id: string) => id.replace(/^e2e-seed-0*(\d+)$/, "e2e-seed-$1");
// Relies on the row's title and meta spans producing a whitespace-separated accessible name.
const jobButton = (page: import("@playwright/test").Page, id: string) => page.getByRole("button", { name: new RegExp(`^consult · ${sessionOf(id)}(\\s|$)`) });

test("deep links open a job", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-042");
  await expect(page.getByRole("heading", { name: "Job e2e-seed-042" })).toBeVisible();
  await expect(page.getByText("Seeded output 42")).toBeVisible();
});

test("shows at least 25 visible job rows at 1440x900", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/dashboard/jobs");
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();

  const metrics = await page.getByRole("navigation", { name: "Jobs" }).evaluate((nav) => {
    const listRegion = nav.closest("section") ?? nav.parentElement ?? nav;
    const containerRect = listRegion.getBoundingClientRect();
    const visibleTop = Math.max(0, containerRect.top);
    const visibleBottom = Math.min(window.innerHeight, containerRect.bottom);
    const buttons = Array.from(nav.querySelectorAll("button"));
    const visibleButtons = buttons.filter((button) => {
      const rect = button.getBoundingClientRect();
      return rect.height > 0 && rect.top >= visibleTop - 1 && rect.bottom <= visibleBottom + 1;
    });
    const first = visibleButtons[0];
    const firstHeight = first ? Math.round(first.getBoundingClientRect().height) : 0;
    const minFontSize = first
      ? Math.min(
          ...Array.from(first.querySelectorAll("span"))
            .filter((el) => el.textContent && el.textContent.trim().length > 0)
            .map((el) => Number.parseFloat(getComputedStyle(el).fontSize)),
        )
      : 0;
    return { visibleCount: visibleButtons.length, firstHeight, minFontSize };
  });

  expect(metrics.visibleCount).toBeGreaterThanOrEqual(25);
  expect(metrics.firstHeight).toBe(28);
  expect(metrics.minFontSize).toBeGreaterThanOrEqual(13);
});

test("redirects filtered /dashboard/ bookmarks to /dashboard/jobs and shows the sidebar shell", async ({ page }) => {
  await page.goto("/dashboard/?state=succeeded");
  await expect(page).toHaveURL(/\/dashboard\/jobs\?state=succeeded$/);
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
  await expect(nav.getByRole("link", { name: "Live" })).toHaveAttribute("href", "/dashboard/");
  await expect(nav.getByRole("link", { name: "Board" })).toHaveAttribute("href", "/dashboard/board");

  await nav.getByRole("link", { name: "Board" }).click();
  await expect(page).toHaveURL(/\/dashboard\/board$/);
  await expect(page.getByRole("banner").getByRole("group", { name: "Theme" })).toBeVisible();
});

test("collapses the sidebar to icons at 900 px and covers the list with detail below 1100 px", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 900 });
  await page.goto("/dashboard/jobs");
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();

  const sidebarBox = await page.getByRole("complementary", { name: "Sidebar" }).boundingBox();
  expect(sidebarBox?.width ?? 999).toBeLessThanOrEqual(64);
  await expect(page.getByRole("region", { name: "Job detail" })).toHaveCount(0);

  await jobButton(page, "e2e-seed-100").click();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-100" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Job list" })).toHaveCount(0);

  await page.keyboard.press("Escape");
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job list" })).toBeVisible();
});

test("filters narrow the list and load more reveals the oldest seeded job", async ({ page }) => {
  await page.goto("/dashboard/jobs");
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
  await page.goto("/dashboard/jobs/e2e-seed-090");
  const transcript = page.getByRole("tab", { name: "Transcript" });
  await expect(transcript).toHaveAttribute("aria-selected", "true");

  await page.getByRole("tab", { name: "Result" }).click();
  await expect(page).toHaveURL(/[?&]tab=result/);
  await expect(page.getByRole("tabpanel", { name: "Result" })).toContainText("Seeded result 90");

  await page.getByRole("tab", { name: "Metadata" }).click();
  await expect(page).toHaveURL(/[?&]tab=metadata/);
  await expect(page.getByRole("tabpanel", { name: "Metadata" })).toContainText("e2e-project");

  await jobButton(page, "e2e-seed-091").click();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-091" })).toBeVisible();
  await expect(page).toHaveURL(/jobs\/e2e-seed-091\?tab=metadata/);

  await page.goBack();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-090" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");

  await page.goForward();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-091" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");

  await page.goto("/dashboard/jobs/e2e-seed-090?tab=prompt");
  await expect(page.getByRole("tabpanel", { name: "Prompt" })).toContainText("Seeded dashboard job 90");
});

test("the transcript loads to the end after a live job finishes", async ({ page, request }) => {
  const jobId = await submitJob(request, "E2E live transcript");
  await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
  await expect(page.getByRole("heading", { name: `Job ${jobId}` })).toBeVisible();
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
  await expect(thinking).toHaveAttribute("aria-expanded", "true");
  await expect(transcript.getByText("weighing options")).toBeVisible();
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

test("keyboard shortcuts navigate views, rows, tabs, search, help overlay, and theme via palette", async ({ page }) => {
  await page.goto("/dashboard/jobs");
  await expect(jobButton(page, "e2e-seed-100")).toBeVisible();

  // j and k select rows; Enter focuses the detail pane; 1-4 switch tabs.
  await page.keyboard.press("j");
  await expect(page).toHaveURL(/\/dashboard\/jobs\/[^/?]+$/);
  const firstUrl = page.url();
  await page.keyboard.press("j");
  await expect(page).not.toHaveURL(firstUrl);
  expect(page.url()).toMatch(/\/dashboard\/jobs\/[^/?]+$/);
  await page.keyboard.press("k");
  await expect(page).toHaveURL(firstUrl);

  await page.keyboard.press("Enter");
  await expect(page.getByRole("region", { name: "Job detail" })).toBeFocused();

  await page.keyboard.press("2");
  await expect(page.getByRole("tab", { name: "Prompt" })).toHaveAttribute("aria-selected", "true");
  await expect(page).toHaveURL(/[?&]tab=prompt/);
  await page.keyboard.press("3");
  await expect(page.getByRole("tab", { name: "Result" })).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("4");
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("1");
  await expect(page.getByRole("tab", { name: "Transcript" })).toHaveAttribute("aria-selected", "true");

  // / focuses the search input without typing /; keys and Ctrl+K inside it do not fire shortcuts.
  await page.keyboard.press("/");
  const search = page.getByLabel("Search jobs");
  await expect(search).toBeFocused();
  await expect(search).toHaveValue("");
  await page.keyboard.type("?c");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.keyboard.press("Control+k");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.keyboard.press("Control+a");
  await page.keyboard.press("Backspace");
  await page.keyboard.type("e2e-seed-042");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/[?&]q=e2e-seed-042/);
  await expect(jobButton(page, "e2e-seed-042")).toBeVisible();

  // Move focus out of the search input, then open and close ? help overlay returning focus.
  const searchButton = page.getByRole("button", { name: "Search" });
  await page.keyboard.press("Tab");
  await expect(searchButton).toBeFocused();
  await page.keyboard.press("?");
  const helpDialog = page.getByRole("dialog", { name: "Keyboard shortcuts" });
  await expect(helpDialog).toBeVisible();
  await expect(helpDialog.getByText("Open the command palette")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(helpDialog).toHaveCount(0);
  await expect(searchButton).toBeFocused();

  // g sequences navigate views.
  await page.keyboard.press("g");
  await page.keyboard.press("b");
  await expect(page).toHaveURL(/\/dashboard\/board$/);
  await page.keyboard.press("g");
  await page.keyboard.press("j");
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await page.keyboard.press("g");
  await page.keyboard.press("l");
  await expect(page).toHaveURL(/\/dashboard\/$/);

  // Command palette switches theme to Dark and Light in sync with ThemeToggle.
  await page.keyboard.press("Control+k");
  await expect(page.getByRole("combobox", { name: "Command palette" })).toBeFocused();
  await page.keyboard.type("dark");
  await page.keyboard.press("Enter");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect(page.getByRole("button", { name: "Dark" })).toHaveAttribute("aria-pressed", "true");

  await page.keyboard.press("Control+k");
  await expect(page.getByRole("combobox", { name: "Command palette" })).toBeFocused();
  await page.keyboard.type("light");
  await page.keyboard.press("Enter");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(page.getByRole("button", { name: "Light" })).toHaveAttribute("aria-pressed", "true");
});
