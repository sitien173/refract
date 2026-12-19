import { expect, test } from "@playwright/test";

test("lists the seeded board, opens it, and shows a checkpoint diff", async ({ page }) => {
  await page.goto("/dashboard/");
  await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Boards" }).click();
  await expect(page).toHaveURL(/\/dashboard\/boards$/);
  await expect(page.getByRole("heading", { level: 1, name: "Boards" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Boards" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("heading", { level: 2, name: /board-project$/ })).toBeVisible();

  await page.getByRole("link", { name: "e2e-board" }).click();
  await expect(page).toHaveURL(/\/dashboard\/boards\/[^/]+$/);
  await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
  await expect(page.getByRole("region", { name: "State" })).toContainText("Review phase 1");
  const phases = page.getByRole("table", { name: "Phases" });
  await expect(phases.getByRole("row", { name: /Change the app done src\/app\.py/ })).toBeVisible();
  await expect(phases.getByRole("row", { name: /Write the notes todo NOTES\.md/ })).toBeVisible();

  const timeline = page.getByRole("list", { name: "Post timeline" });
  await expect(timeline.getByRole("article")).toHaveCount(2);
  await expect(timeline.getByRole("article", { name: "prompt from coordinator" }).locator("strong")).toHaveText("app.py");
  await expect(timeline.getByRole("article", { name: "note from job e2e-seed-000" })).toContainText("To role:coordinator");

  await page.getByRole("button", { name: "Show diff" }).click();
  const diff = page.getByRole("region", { name: "Diff" });
  await expect(diff.getByText("modified src/app.py")).toBeVisible();
  await expect(diff.getByText("added NOTES.md")).toBeVisible();
  await expect(diff.locator("pre")).toContainText("+print('two')");

  await page.getByRole("link", { name: "All boards" }).click();
  await expect(page).toHaveURL(/\/dashboard\/boards$/);
});

test.describe("on a 414 px screen", () => {
  test.use({ viewport: { width: 414, height: 896 }, hasTouch: true });

  test("lists phases without a table and does not scroll sideways", async ({ page }) => {
    await page.goto("/dashboard/boards");
    await page.getByRole("link", { name: "e2e-board" }).click();
    await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
    await expect(page.getByRole("table", { name: "Phases" })).toHaveCount(0);
    await expect(page.getByText("Phase 1: Change the app")).toBeVisible();
    const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, inner: window.innerWidth }));
    expect(widths.scroll).toBeLessThanOrEqual(widths.inner);
  });
});
