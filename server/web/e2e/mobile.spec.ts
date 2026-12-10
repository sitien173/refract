import { expect, type Locator, type Page, test } from "@playwright/test";
import { jobState, submitJob } from "./helpers";

const VIEWPORT_WIDTH = 414;
const VIEWPORT_HEIGHT = 896;
const BOTTOM_THRESHOLD_PX = 24;

test.use({ viewport: { width: VIEWPORT_WIDTH, height: VIEWPORT_HEIGHT }, hasTouch: true });

async function expectNoHorizontalScroll(page: Page): Promise<void> {
  const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, inner: window.innerWidth }));
  expect(widths.scroll).toBeLessThanOrEqual(widths.inner);
}

async function expectInsideViewport(locator: Locator): Promise<void> {
  const box = await locator.boundingBox();
  expect(box).not.toBeNull();
  if (!box) return;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(VIEWPORT_WIDTH);
  expect(box.y).toBeGreaterThanOrEqual(0);
  expect(box.y + box.height).toBeLessThanOrEqual(VIEWPORT_HEIGHT);
}

const jobsNav = (page: Page) => page.getByRole("navigation", { name: "Jobs" });
const firstJob = (page: Page) => jobsNav(page).getByRole("button").first();
// The first listed job is a metrics seed whose detail does not load, so detail tests open a regular seeded job.
const seededJob = (page: Page) => jobsNav(page).getByRole("button", { name: /^consult · e2e-seed-100(\s|$)/ });

test("overview fits a 414 px screen", async ({ page }) => {
  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { name: "Now running" })).toBeVisible();
  await expectNoHorizontalScroll(page);

  const range = page.getByRole("button", { name: "30 days" });
  await range.click();
  await expect(range).toHaveAttribute("aria-pressed", "true");
  await expectNoHorizontalScroll(page);
});

test("jobs list and filters fit a 414 px screen", async ({ page }) => {
  await page.goto("/dashboard/jobs");
  await expect(firstJob(page)).toBeVisible();
  await expectNoHorizontalScroll(page);

  await page.getByText("Filters", { exact: true }).tap();
  const trigger = page.getByRole("combobox", { name: "Filter by repository" });
  await expect(trigger).toBeVisible();
  await expectInsideViewport(trigger);
  await trigger.tap();
  const popup = page.locator('[data-slot="select-content"]');
  await expect(popup).toBeVisible();
  await expectInsideViewport(popup);

  await page.getByRole("option").nth(1).tap();
  await expect(page).toHaveURL(/[?&](repo|project)=/);
  await expectNoHorizontalScroll(page);
});

test("job detail works on a 414 px screen", async ({ page }) => {
  await page.goto("/dashboard/jobs");
  await seededJob(page).tap();
  await expect(page).toHaveURL(/\/dashboard\/jobs\/[^/?]+/);
  await expect(jobsNav(page)).toBeHidden();
  await expect(page.getByRole("heading", { name: "Refract dashboard" })).toBeHidden();
  await expect(page.getByRole("button", { name: "All jobs" })).toBeVisible();
  await expectNoHorizontalScroll(page);

  for (const name of ["Transcript", "Prompt", "Result", "Metadata", "Attempts"]) {
    const tab = page.getByRole("tab", { name });
    await tab.tap();
    await expect(tab).toHaveAttribute("aria-selected", "true");
    await expectNoHorizontalScroll(page);
  }

  await page.getByRole("button", { name: "All jobs" }).tap();
  await expect(page).toHaveURL(/\/dashboard\/jobs(\?.*)?$/);
  await expect(jobsNav(page)).toBeVisible();
  await expectNoHorizontalScroll(page);

  await seededJob(page).tap();
  await expect(page.getByRole("button", { name: "All jobs" })).toBeVisible();
  await page.goBack();
  await expect(jobsNav(page)).toBeVisible();
  await expect(page.getByRole("button", { name: "All jobs" })).toBeHidden();
  await expectNoHorizontalScroll(page);
});

// Copies of the helpers in console.spec.ts, which does not export them.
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

test("jump to latest lands at the bottom on a 414 px screen", async ({ page }) => {
  const initialRows = 50;
  const appendedRows = 500;
  const tallTailStart = initialRows + appendedRows - 25;
  const groups = Array.from({ length: initialRows + appendedRows }, (_, i) => mixedRowEvents(i, tallTailStart));
  const topToolEvents = [
    { attempt: 1, kind: "tool.started", entity_id: "c0", data: { tool: "Bash", input: { command: "echo top" } } },
    { attempt: 1, kind: "tool.completed", entity_id: "c0", data: { status: "completed", output: "top tool output" } },
  ];
  const events = [...topToolEvents, ...groups.flat()];
  const initialEventCount = topToolEvents.length + groups.slice(0, initialRows).flat().length;
  let visible = initialEventCount;
  await page.route(/\/dashboard\/api\/jobs\/e2e-seed-042\/output\?after=(\d+)/, async (route) => {
    const after = Number(new URL(route.request().url()).searchParams.get("after"));
    const slice = events.slice(after, visible);
    await route.fulfill({ json: { events: slice, next: after + slice.length, has_more: false, available: true, state: "running", terminal: false } });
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

  await scroller.evaluate((el) => {
    (el as HTMLElement).scrollTop = 0;
  });
  visible = events.length;
  await expect(rows).toHaveCount(initialRows + appendedRows + 1);
  await expect(pill).toBeVisible();

  await pill.tap();
  await expect(pill).toHaveCount(0);
  await expect(transcript.getByText(`long message ${initialRows + appendedRows - 1}`, { exact: true })).toBeInViewport();
  await expect.poll(overshoot).toBeLessThanOrEqual(BOTTOM_THRESHOLD_PX);
  await expectNoHorizontalScroll(page);
});

test("job action dialogs fit a 414 px screen", async ({ page, request }) => {
  const open = async (id: string) => {
    await page.goto(`/dashboard/jobs/${encodeURIComponent(id)}`);
    await expect(page.getByRole("heading", { name: `Job ${id}` })).toBeVisible();
  };
  const cancelQuietly = async (id: string) => {
    const state = await jobState(request, id).catch(() => "succeeded");
    if (state === "running" || state === "queued") {
      await request.post(`/dashboard/api/jobs/${encodeURIComponent(id)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
    }
  };

  // The seeded daemon runs few jobs at once, so each job finishes or is cancelled before the next one starts.
  const doneId = await submitJob(request, "E2E mobile retry source job");
  await expect.poll(() => jobState(request, doneId), { timeout: 20_000 }).toBe("succeeded");
  await open(doneId);
  // Retry runs on one tap and opens no dialog, so only the button is checked.
  const retry = page.getByRole("button", { name: "Retry job" });
  await expect(retry).toBeEnabled();
  await expectInsideViewport(retry);

  const blockedId = await submitJob(request, "E2E_MODE=block\nE2E mobile blocking job");
  try {
    await expect.poll(() => jobState(request, blockedId), { timeout: 20_000 }).toBe("running");
    await open(blockedId);
    await page.getByRole("button", { name: "Cancel job" }).tap();
    const cancelDialog = page.getByRole("alertdialog");
    await expect(cancelDialog).toBeVisible();
    await expectInsideViewport(cancelDialog);
    await cancelDialog.getByRole("button", { name: "Confirm cancellation" }).tap();
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Cancellation requested");
  } finally {
    await cancelQuietly(blockedId);
  }
  await expect.poll(() => jobState(request, blockedId), { timeout: 20_000 }).toBe("cancelled");

  const question = "Which mobile e2e branch should run?";
  const askId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  try {
    await expect
      .poll(
        async () => {
          const response = await request.get(`/dashboard/api/jobs/${encodeURIComponent(askId)}`);
          return ((await response.json()) as { pending_question: { text: string } | null }).pending_question?.text ?? null;
        },
        { timeout: 20_000 },
      )
      .toBe(question);
    await open(askId);
    await page.getByRole("button", { name: "Answer question" }).tap();
    const answerDialog = page.getByRole("dialog");
    await expect(answerDialog).toBeVisible();
    await expectInsideViewport(answerDialog);
    await answerDialog.getByRole("button", { name: "Close" }).tap();
    await expect(answerDialog).toBeHidden();
  } finally {
    await cancelQuietly(askId);
  }
});

async function expectQuotasJumpClearsNav(page: Page): Promise<void> {
  await page.getByRole("region", { name: "Quota summary" }).getByRole("link").first().tap();
  await expect(page).toHaveURL(/\/dashboard\/#quotas$/);
  const quotas = page.locator("#quotas");
  await expect(quotas).toBeInViewport();
  const navBox = await page.getByRole("banner").boundingBox();
  const quotasBox = await quotas.boundingBox();
  expect(navBox).not.toBeNull();
  expect(quotasBox).not.toBeNull();
  if (!navBox || !quotasBox) return;
  expect(quotasBox.y).toBeGreaterThanOrEqual(navBox.y + navBox.height);
  await expectNoHorizontalScroll(page);
}

test("quota pill opens the quotas section on a 414 px screen", async ({ page }) => {
  await page.goto("/dashboard/jobs");
  await expect(firstJob(page)).toBeVisible();
  await expectQuotasJumpClearsNav(page);
});

test("quota pill on the overview scrolls to the quotas section on a 414 px screen", async ({ page }) => {
  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { name: "Now running" })).toBeVisible();
  expect(await page.evaluate(() => window.scrollY)).toBe(0);
  await expectQuotasJumpClearsNav(page);
});
