import { expect, test } from "@playwright/test";

test("lists the seeded board on Overview, opens it, and shows a checkpoint diff", async ({ page }) => {
  await page.goto("/dashboard/");
  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Boards" })).toHaveCount(0);
  const boards = page.getByRole("region", { name: "Boards", exact: true });
  await expect(boards.getByRole("heading", { level: 2, name: "Boards" })).toBeVisible();
  await expect(boards.getByRole("heading", { level: 3, name: /board-project$/ })).toBeVisible();

  await page.getByRole("link", { name: "e2e-board", exact: true }).click();
  await expect(page).toHaveURL(/\/dashboard\/boards\/[^/]+$/);
  await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("region", { name: "Summary", exact: true })).toContainText("Review phase 1");
  const phases = page.getByRole("region", { name: "Phases", exact: true });
  const timelinePhases = phases.getByRole("list", { name: "Phase timeline" });
  await expect(timelinePhases.getByRole("button", { name: "Phase 2: Write the notes" })).toBeVisible();
  await expect(timelinePhases).toContainText("todo");
  await phases.getByRole("button", { name: /Completed phases \(1\)/ }).click();
  const completed = phases.getByRole("list", { name: "Completed phases" });
  await completed.getByRole("button", { name: "Phase 1: Change the app" }).click();
  await expect(completed).toContainText("done");
  await expect(completed).toContainText("src/app.py");

  const timeline = page.getByRole("list", { name: "Post timeline" });
  // The prompt, the result and the note of the seeded worker job, and the result of the host job.
  await expect(timeline.getByRole("listitem")).toHaveCount(4);
  const detail = page.getByRole("region", { name: "Selected post" });
  await timeline.getByRole("button", { name: /prompt.*Coordinator/ }).click();
  await expect(detail.locator("strong")).toHaveText("app.py");
  // A post by a board job names its worker and shows the short job and worker session IDs.
  const note = timeline.getByRole("button", { name: /^note.*worker · .*Job e2e-boar · Session 7b1e0d44/ });
  await expect(note.getByText("Session 7b1e0d44", { exact: true })).toHaveAttribute("title", "7b1e0d44-e2e-worker-session");
  await note.click();
  await expect(detail).toContainText("role:coordinator");
  await expect(detail.getByText("Session", { exact: true }).locator("xpath=following-sibling::dd[1]")).toContainText("7b1e0d44-e2e-worker-session");
  await expect(detail.getByRole("button", { name: "Copy session ID 7b1e0d44…" })).toBeVisible();
  await expect(detail.getByRole("link", { name: "Open job e2e-board-worker in the console" })).toBeVisible();

  const agents = page.getByRole("region", { name: "Agents", exact: true });
  const workerCard = agents.getByRole("listitem").filter({ hasText: "e2e-board-worker" });
  await expect(workerCard.getByText("Session", { exact: true }).locator("xpath=following-sibling::dd[1]")).toContainText("7b1e0d44-e2e-worker-session");

  await page.getByRole("button", { name: "Show diff" }).click();
  const diff = page.getByRole("region", { name: "Diff" });
  const changed = diff.getByRole("navigation", { name: "Changed files" });
  await expect(changed.getByRole("listitem").filter({ hasText: "src/app.py" })).toContainText("modified");
  await expect(changed.getByRole("listitem").filter({ hasText: "NOTES.md" })).toContainText("added");
  await expect(diff.getByRole("list", { name: "File diffs" })).toContainText("print('two')");
  await diff.getByRole("button", { name: "Raw patch" }).click();
  await expect(diff.locator("pre")).toContainText("+print('two')");

  await page.getByRole("main").getByRole("link", { name: "Overview" }).click();
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("region", { name: "Boards", exact: true })).toBeVisible();
});

test("selecting a phase on the board page shows its journal from the server", async ({ page }) => {
  await page.goto("/dashboard/");
  await page.getByRole("link", { name: "e2e-board", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Phase 1 journal" })).toHaveCount(0);

  await page.getByRole("button", { name: /Completed phases \(1\)/ }).click();
  await page.getByRole("button", { name: "Journal for phase 1" }).click();
  const journal = page.getByRole("region", { name: "Phase 1 journal" });
  await expect(journal.getByText("Status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("done");
  await expect(journal.getByText("Summary", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("The app prints two.");
  await expect(journal.getByText("Spec status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("PASS");
  await expect(journal.getByText("Quality status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("Not set");
  await expect(journal.getByRole("row", { name: /e2e-host-worker worker succeeded sonnet/ })).toBeVisible();
  const posts = journal.getByRole("list", { name: "Phase posts" });
  await expect(posts.getByRole("listitem")).toHaveCount(4);
  await expect(posts.getByRole("listitem").nth(1)).toContainText("result from job e2e-board-worker");
  await expect(posts.getByRole("listitem").nth(2)).toContainText("note from job e2e-board-worker");
  await expect(posts.getByRole("listitem").nth(2)).toContainText("Done. The patch touches");
  await expect(posts.getByRole("listitem").nth(3)).toContainText("result from job e2e-host-worker");
  await expect(posts.getByRole("listitem").nth(3)).toContainText("Phase 1 is implemented.");
  await expect(journal.getByText(/pending/i)).toHaveCount(0);

  await page.getByRole("button", { name: "Journal for phase 2" }).click();
  const second = page.getByRole("region", { name: "Phase 2 journal" });
  await expect(second.getByText("Spec status", { exact: true }).locator("xpath=following-sibling::dd[1]")).toHaveText("Not set");
  await expect(second.getByText("No jobs yet.")).toBeVisible();
  await expect(second.getByText("No posts yet.")).toBeVisible();
});

test("a direct board URL opens the board page and the list URL redirects to Overview", async ({ page }) => {
  await page.goto("/dashboard/");
  await page.getByRole("link", { name: "e2e-board", exact: true }).click();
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

  test("lists phases without a table and does not scroll sideways, also with the diff open", async ({ page }) => {
    await page.goto("/dashboard/");
    await page.getByRole("link", { name: "e2e-board", exact: true }).click();
    await expect(page.getByRole("heading", { level: 1, name: "e2e-board" })).toBeVisible();
    await expect(page.getByRole("table", { name: "Phases" })).toHaveCount(0);
    await page.getByRole("button", { name: /Completed phases \(1\)/ }).click();
    const completed = page.getByRole("list", { name: "Completed phases" });
    await expect(completed.getByRole("button", { name: "Phase 1: Change the app" })).toBeVisible();
    const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, inner: window.innerWidth }));
    expect(widths.scroll).toBeLessThanOrEqual(widths.inner);

    await page.getByRole("button", { name: "Show diff" }).click();
    await page.getByRole("button", { name: "Expand all files" }).click();
    await expect(page.getByRole("list", { name: "File diffs" })).toContainText("print('two')");
    const diffWidths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, inner: window.innerWidth }));
    expect(diffWidths.scroll).toBeLessThanOrEqual(diffWidths.inner);
  });
});
