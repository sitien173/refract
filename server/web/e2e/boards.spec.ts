import { expect, test } from "@playwright/test";

test("lists the seeded board on Overview, opens it, and shows a checkpoint diff", async ({ page }) => {
  await page.goto("/dashboard/");
  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Boards" })).toHaveCount(0);
  const boards = page.getByRole("region", { name: "Boards", exact: true });
  await expect(boards.getByRole("heading", { level: 2, name: "Boards" })).toBeVisible();
  await expect(boards.getByRole("heading", { level: 3, name: /board-project$/ })).toBeVisible();

  await page.getByRole("link", { name: "e2e-board" }).click();
  await expect(page).toHaveURL(/\/dashboard\/boards\/[^/]+$/);
  await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("region", { name: "State" })).toContainText("Review phase 1");
  const phases = page.getByRole("table", { name: "Phases" });
  await expect(phases.getByRole("row", { name: /Change the app done src\/app\.py/ })).toBeVisible();
  await expect(phases.getByRole("row", { name: /Write the notes todo NOTES\.md/ })).toBeVisible();

  const timeline = page.getByRole("list", { name: "Post timeline" });
  await expect(timeline.getByRole("article")).toHaveCount(3);
  await expect(timeline.getByRole("article", { name: "prompt from coordinator" }).locator("strong")).toHaveText("app.py");
  await expect(timeline.getByRole("article", { name: "note from job e2e-seed-000" })).toContainText("To role:coordinator");

  await page.getByRole("button", { name: "Show diff" }).click();
  const diff = page.getByRole("region", { name: "Diff" });
  await expect(diff.getByText("modified src/app.py")).toBeVisible();
  await expect(diff.getByText("added NOTES.md")).toBeVisible();
  await expect(diff.locator("pre")).toContainText("+print('two')");

  await page.getByRole("main").getByRole("link", { name: "Overview" }).click();
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("region", { name: "Boards", exact: true })).toBeVisible();
});

test("selecting a phase on the board page shows its journal from the server", async ({ page }) => {
  await page.goto("/dashboard/");
  await page.getByRole("link", { name: "e2e-board" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Phase 1 journal" })).toHaveCount(0);

  await page.getByRole("button", { name: "Journal for phase 1" }).click();
  const journal = page.getByRole("region", { name: "Phase 1 journal" });
  await expect(journal.getByText("Status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("done");
  await expect(journal.getByText("Summary", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("The app prints two.");
  await expect(journal.getByText("Spec status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("PASS");
  await expect(journal.getByText("Quality status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("Not set");
  await expect(journal.getByRole("row", { name: /e2e-host-worker worker succeeded sonnet/ })).toBeVisible();
  const posts = journal.getByRole("list", { name: "Phase posts" });
  await expect(posts.getByRole("listitem")).toHaveCount(3);
  await expect(posts.getByRole("listitem").nth(1)).toContainText("note from job e2e-seed-000");
  await expect(posts.getByRole("listitem").nth(1)).toContainText("Done. The patch touches");
  await expect(posts.getByRole("listitem").nth(2)).toContainText("result from job e2e-host-worker");
  await expect(posts.getByRole("listitem").nth(2)).toContainText("Phase 1 is implemented.");
  await expect(journal.getByText(/pending/i)).toHaveCount(0);

  await page.getByRole("button", { name: "Journal for phase 2" }).click();
  const second = page.getByRole("region", { name: "Phase 2 journal" });
  await expect(second.getByText("Spec status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("Not set");
  await expect(second.getByText("No jobs yet.")).toBeVisible();
  await expect(second.getByText("No posts yet.")).toBeVisible();
});

test("a direct board URL opens the board page and the list URL redirects to Overview", async ({ page }) => {
  await page.goto("/dashboard/");
  await page.getByRole("link", { name: "e2e-board" }).click();
  await expect(page).toHaveURL(/\/dashboard\/boards\/[^/]+$/);
  const boardUrl = page.url();
  await page.goto(boardUrl);
  await expect(page).toHaveURL(boardUrl);
  await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();

  await page.goto("/dashboard/boards");
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
});

test.describe("on a 414 px screen", () => {
  test.use({ viewport: { width: 414, height: 896 }, hasTouch: true });

  test("lists phases without a table and does not scroll sideways", async ({ page }) => {
    await page.goto("/dashboard/");
    await page.getByRole("link", { name: "e2e-board" }).click();
    await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
    await expect(page.getByRole("table", { name: "Phases" })).toHaveCount(0);
    await expect(page.getByText("Phase 1: Change the app")).toBeVisible();
    const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, inner: window.innerWidth }));
    expect(widths.scroll).toBeLessThanOrEqual(widths.inner);
  });
});
