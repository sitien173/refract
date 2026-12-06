import { expect, type Page, test } from "@playwright/test";
import { jobState, submitJob } from "./helpers";

const shortId = (id: string) => id.slice(0, 8);

async function measureVisibleLiveRows(page: Page) {
  return page.getByRole("navigation", { name: "Live jobs" }).evaluate((nav) => {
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
    return {
      visibleCount: visibleButtons.length,
      firstHeight,
      minFontSize,
      visibleTexts: visibleButtons.map((button) => button.textContent ?? ""),
    };
  });
}

function rowRank(text: string): number {
  if (text.includes("Waiting")) return 0;
  if (text.includes("running")) return 1;
  return 2;
}

test("shows at least 20 active jobs with pending question flags at 1440x900 without scrolling in light and dark themes", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/dashboard/");

  await expect(page.getByRole("heading", { level: 1, name: "Live" })).toBeVisible();
  const viewsNav = page.getByRole("navigation", { name: "Views" });
  await expect(viewsNav.getByRole("link", { name: "Live" })).toHaveAttribute("aria-current", "page");

  const liveNav = page.getByRole("navigation", { name: "Live jobs" });
  await expect(liveNav.getByRole("button", { name: /live-00-.*Waiting.*running/i })).toBeVisible({ timeout: 20_000 });
  await expect(liveNav.getByRole("button", { name: /live-01-.*running/i })).toBeVisible({ timeout: 20_000 });

  for (const theme of ["Light", "Dark"] as const) {
    await page.getByRole("button", { name: theme }).click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme.toLowerCase());

    const metrics = await measureVisibleLiveRows(page);
    expect(metrics.visibleCount).toBeGreaterThanOrEqual(20);
    expect(metrics.firstHeight).toBe(28);
    expect(metrics.minFontSize).toBeGreaterThanOrEqual(13);
    const ranks = metrics.visibleTexts.map(rowRank);
    expect(ranks).toContain(0);
    expect(ranks).toContain(1);
    expect(ranks).toContain(2);
    for (let i = 1; i < ranks.length; i += 1) {
      expect(ranks[i]).toBeGreaterThanOrEqual(ranks[i - 1]);
    }
  }
});

test("opens Live on unknown paths, supports /dashboard/?job=<id>, and replaces history on j/k moves", async ({ page }) => {
  await page.goto("/dashboard/targets");
  await expect(page.getByRole("heading", { level: 1, name: "Live" })).toBeVisible();
  const liveNav = page.getByRole("navigation", { name: "Live jobs" });
  await expect(liveNav.getByRole("button", { name: /live-00-.*Waiting.*running/i })).toBeVisible({ timeout: 20_000 });

  await liveNav.getByRole("button", { name: /live-00-/ }).click();
  await expect(page).toHaveURL(/\/dashboard\/\?job=live-00-ask$/);
  await expect(page.getByRole("heading", { name: "Job live-00-ask" })).toBeVisible();

  // Step between two adjacent seeded queued rows so parallel specs adding newer active jobs cannot reorder them mid-move.
  await liveNav.getByRole("button", { name: /live-10-/ }).click();
  await expect(page).toHaveURL(/\/dashboard\/\?job=live-10-q$/);
  await expect(page.getByRole("heading", { name: "Job live-10-q" })).toBeVisible();

  const historyBefore = await page.evaluate(() => history.length);
  await page.keyboard.press("j");
  await expect(page).toHaveURL(/\/dashboard\/\?job=live-09-q$/);
  expect(await page.evaluate(() => history.length)).toBe(historyBefore);

  await page.keyboard.press("k");
  await expect(page).toHaveURL(/\/dashboard\/\?job=live-10-q$/);
  expect(await page.evaluate(() => history.length)).toBe(historyBefore);

  await liveNav.getByRole("button", { name: /live-00-/ }).click();
  await expect(page).toHaveURL(/\/dashboard\/\?job=live-00-ask$/);
  await page.keyboard.press("2");
  await expect(page).toHaveURL(/\/dashboard\/\?job=live-00-ask&tab=prompt$/);
  await expect(page.getByRole("tab", { name: "Prompt" })).toHaveAttribute("aria-selected", "true");

  await page.goto("/dashboard/?job=live-01-run&tab=metadata");
  await expect(page.getByRole("heading", { level: 1, name: "Live" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Job live-01-run" })).toBeVisible();
  await expect(page.getByRole("tab", { name: "Metadata" })).toHaveAttribute("aria-selected", "true");
});

test("keeps an ended job open in the Live detail pane after answering until another job is selected", async ({ page, request }) => {
  const question = "Should the live e2e job finish?";
  const jobId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  try {
    await page.goto("/dashboard/");
    const liveNav = page.getByRole("navigation", { name: "Live jobs" });
    const row = liveNav.getByRole("button", { name: new RegExp(`${shortId(jobId)}.*Waiting.*running`, "i") });
    await expect(row).toBeVisible({ timeout: 20_000 });

    await row.click();
    await expect(page).toHaveURL(new RegExp(`/dashboard/\\?job=${encodeURIComponent(jobId)}$`));
    await expect(page.getByRole("heading", { name: `Job ${jobId}` })).toBeVisible();

    await page.keyboard.press("a");
    await expect(page.getByRole("dialog", { name: "Answer question" })).toBeVisible();
    await expect(page.getByText(question)).toBeVisible();
    await page.getByLabel("Your answer").fill("proceed live");
    await page.getByRole("button", { name: "Send answer" }).click();
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Answer sent");

    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("succeeded");
    await expect(liveNav.getByRole("button", { name: new RegExp(shortId(jobId)) })).toHaveCount(0, { timeout: 20_000 });
    await expect(page.getByRole("heading", { name: `Job ${jobId}` })).toBeVisible();
    await expect(page.getByRole("region", { name: "Job detail" }).getByText("succeeded", { exact: true })).toBeVisible({ timeout: 20_000 });

    await liveNav.getByRole("button", { name: /live-01-/ }).click();
    await expect(page.getByRole("heading", { name: "Job live-01-run" })).toBeVisible();
  } finally {
    await request.post(`/dashboard/api/jobs/${encodeURIComponent(jobId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
  }
});

test("redirects /dashboard/?job=<id>&state=succeeded to /dashboard/jobs and opens that job", async ({ page }) => {
  await page.goto("/dashboard/?job=e2e-seed-042&state=succeeded");
  await expect(page).toHaveURL(/\/dashboard\/jobs\?job=e2e-seed-042&state=succeeded$/);
  await expect(page.getByRole("heading", { level: 1, name: "Jobs" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Job e2e-seed-042" })).toBeVisible();
});
