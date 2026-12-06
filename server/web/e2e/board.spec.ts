import { randomUUID } from "node:crypto";
import { expect, type Locator, type Page, test } from "@playwright/test";
import { createCard } from "./helpers";

async function selectCardInTodo(page: Page, todoSection: Locator, targetId: string) {
  for (let step = 0; step < 40; step += 1) {
    const direction = await todoSection.evaluate((section, id) => {
      const target = section.querySelector<HTMLElement>(`a[data-board-card="${id}"]`);
      if (!target) return "missing" as const;
      if (target.getAttribute("data-selected") === "true") return "done" as const;
      const links = Array.from(section.querySelectorAll<HTMLElement>("a[data-board-card]"));
      const targetIndex = links.indexOf(target);
      const selectedIndex = links.findIndex((el) => el.getAttribute("data-selected") === "true");
      if (selectedIndex !== -1) return selectedIndex < targetIndex ? ("j" as const) : ("k" as const);
      const anySelected = document.querySelector('a[data-board-card][data-selected="true"]');
      return anySelected ? ("h" as const) : ("j" as const);
    }, targetId);
    if (direction === "done") return;
    if (direction === "missing") throw new Error(`Target card ${targetId} is not in TODO column`);
    await page.keyboard.press(direction);
  }
}

test("shows card detail in the SplitView pane at 1440x900 and in CardDialog at 1000 px wide", async ({ page, request }) => {
  const title = `Board spec ${randomUUID()}`;
  const card = await createCard(request, title, "Card body for e2e board test");

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/dashboard/board");

  const todoSection = page.getByRole("region", { name: /^TODO/ }).filter({ has: page.getByText(title) });
  await expect(todoSection.getByText(title)).toBeVisible({ timeout: 20_000 });

  await card.move("in_progress", "Started progress in e2e");
  await page.reload();

  const inProgressSection = page.getByRole("region", { name: /^IN PROGRESS/ }).filter({ has: page.getByText(title) });
  await expect(inProgressSection.getByText(title)).toBeVisible({ timeout: 20_000 });

  const cardLink = inProgressSection.getByRole("link", { name: new RegExp(title) });
  await cardLink.click();

  const detailPane = page.getByRole("region", { name: "Card detail" });
  await expect(detailPane).toBeVisible({ timeout: 10_000 });
  await expect(page.getByRole("dialog", { name: "Card detail" })).toHaveCount(0);
  await expect(detailPane.getByRole("heading", { level: 2, name: title })).toBeVisible();
  await expect(detailPane.getByText("Timeline")).toBeVisible();
  await expect(detailPane.getByText("Started progress in e2e")).toBeVisible();

  await detailPane.getByRole("button", { name: "IN REVIEW" }).click();
  const inReviewSection = page.getByRole("region", { name: /^IN REVIEW/ }).filter({ has: page.getByText(title) });
  await expect(inReviewSection.getByText(title)).toBeVisible({ timeout: 20_000 });

  await detailPane.getByRole("button", { name: "Close" }).click();
  await expect(page).not.toHaveURL(/[?&]card=/);
  await expect(detailPane.getByText("Select a card to view its details.")).toBeVisible();

  await page.setViewportSize({ width: 1000, height: 800 });
  const reviewLink = inReviewSection.getByRole("link", { name: new RegExp(title) });
  await reviewLink.click();

  const dialog = page.getByRole("dialog", { name: "Card detail" });
  await expect(dialog).toBeVisible({ timeout: 10_000 });
  await expect(page.getByRole("region", { name: "Card detail" })).toHaveCount(0);
  await expect(dialog.getByRole("heading", { level: 2, name: title })).toBeVisible();
  await expect(dialog.getByText("Timeline")).toBeVisible();
  await expect(dialog.getByText("Started progress in e2e")).toBeVisible();

  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden({ timeout: 10_000 });
  await expect(page).not.toHaveURL(/[?&]card=/);
  await expect(reviewLink).toBeFocused();
});

test("keyboard-only board workflow selects across columns, opens a card, moves it with m, and reveals archived cards", async ({ page, request }) => {
  const todoTitle = `Board keyboard move ${randomUUID()}`;
  const neighborTitle = `Board keyboard neighbor ${randomUUID()}`;
  const todoCard = await createCard(request, todoTitle, "Keyboard body");
  const neighborCard = await createCard(request, neighborTitle, "Neighbor card");
  await neighborCard.move("in_progress", "Neighbor started");

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/dashboard/board");

  const todoSection = page.getByRole("region", { name: /^TODO/ }).filter({ has: page.getByText(todoTitle) });
  const inProgressSection = page.getByRole("region", { name: /^IN PROGRESS/ }).filter({ has: page.getByText(neighborTitle) });
  await expect(todoSection.getByText(todoTitle)).toBeVisible({ timeout: 20_000 });
  await expect(inProgressSection.getByText(neighborTitle)).toBeVisible({ timeout: 20_000 });

  const todoLink = todoSection.getByRole("link", { name: new RegExp(todoTitle) });
  await selectCardInTodo(page, todoSection, todoCard.id);
  await expect(todoLink).toHaveAttribute("data-selected", "true");
  await expect(page).not.toHaveURL(/[?&]card=/);

  // Move across columns with l and h, then return to todoCard.
  await page.keyboard.press("l");
  await expect(inProgressSection.locator('a[data-selected="true"]')).toHaveCount(1);
  await page.keyboard.press("h");
  await expect(todoSection.locator('a[data-selected="true"]')).toHaveCount(1);

  await selectCardInTodo(page, todoSection, todoCard.id);
  await expect(todoLink).toHaveAttribute("data-selected", "true");

  // Open the selected card in the detail pane with Enter.
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`[?&]card=${encodeURIComponent(todoCard.id)}`));
  const detailPane = page.getByRole("region", { name: "Card detail" });
  await expect(detailPane).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Card detail" })).toHaveCount(0);
  await expect(detailPane.getByRole("heading", { level: 2, name: todoTitle })).toBeVisible();
  await expect(detailPane.getByText("Keyboard body")).toBeVisible();

  // Open the move menu with m and verify Escape returns focus to the selected card.
  await page.keyboard.press("m");
  const moveMenu = page.getByRole("menu", { name: "Move card" });
  await expect(moveMenu).toBeVisible();
  await expect(moveMenu.getByRole("menuitem")).toHaveText(["IN PROGRESS", "CANCELLED", "ARCHIVED"]);
  await page.keyboard.press("Escape");
  await expect(moveMenu).toHaveCount(0);
  await expect(todoLink).toBeFocused();

  // Reopen the move menu with m, move TODO -> IN PROGRESS with ArrowDown + Enter, and verify focus returns to the moved card.
  await page.keyboard.press("m");
  await expect(moveMenu).toBeVisible();
  await page.keyboard.press("ArrowDown");
  await expect(moveMenu.getByRole("menuitem", { name: "IN PROGRESS" })).toBeFocused();
  await page.keyboard.press("Enter");

  await expect(moveMenu).toHaveCount(0);
  const movedSection = page.getByRole("region", { name: /^IN PROGRESS/ }).filter({ has: page.getByText(todoTitle) });
  const movedLink = movedSection.getByRole("link", { name: new RegExp(todoTitle) });
  await expect(movedLink).toBeVisible({ timeout: 20_000 });
  await expect(movedLink).toBeFocused();
  await expect(detailPane.getByText("Moved to IN PROGRESS")).toBeVisible({ timeout: 20_000 });

  // Move IN PROGRESS -> CANCELLED -> ARCHIVED via m, then verify Show archived reveals it.
  await page.keyboard.press("m");
  await expect(moveMenu).toBeVisible();
  await expect(moveMenu.getByRole("menuitem")).toHaveText(["IN REVIEW", "CANCELLED"]);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(moveMenu.getByRole("menuitem", { name: "CANCELLED" })).toBeFocused();
  await page.keyboard.press("Enter");
  const cancelledSection = page.getByRole("region", { name: /^CANCELLED/ }).filter({ has: page.getByText(todoTitle) });
  await expect(cancelledSection.getByRole("link", { name: new RegExp(todoTitle) })).toBeFocused({ timeout: 20_000 });
  await expect(detailPane.getByText("Moved to CANCELLED")).toBeVisible({ timeout: 20_000 });

  await page.keyboard.press("m");
  await expect(moveMenu).toBeVisible();
  await expect(moveMenu.getByRole("menuitem")).toHaveText(["ARCHIVED"]);
  await page.keyboard.press("ArrowDown");
  await expect(moveMenu.getByRole("menuitem", { name: "ARCHIVED" })).toBeFocused();
  await page.keyboard.press("Enter");

  await expect(detailPane.getByText("Moved to ARCHIVED")).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole("region", { name: "Board columns" }).getByText(todoTitle)).toHaveCount(0, { timeout: 20_000 });

  const archivedToggle = page.getByRole("button", { name: "Show archived" });
  await archivedToggle.click();
  await expect(archivedToggle).toHaveAttribute("aria-pressed", "true");
  const archivedSection = page.getByRole("region", { name: /^ARCHIVED/ }).filter({ has: page.getByText(todoTitle) });
  await expect(archivedSection.getByText(todoTitle)).toBeVisible({ timeout: 20_000 });

  // Verify dark and light themes and 13 px minimum font size on the board and card detail pane.
  for (const theme of ["Dark", "Light"] as const) {
    await page.getByRole("button", { name: theme }).click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme.toLowerCase());
    const minFontSize = await page.locator(".board-view").evaluate((root) => {
      const sizes: number[] = [];
      for (const el of root.querySelectorAll("h2, h3, p, span, a, button")) {
        if (el.classList.contains("sr-only") || el.closest(".sr-only")) continue;
        if (!el.textContent || el.textContent.trim().length === 0) continue;
        const rect = el.getBoundingClientRect();
        if (rect.width === 0 || rect.height === 0) continue;
        sizes.push(Number.parseFloat(getComputedStyle(el).fontSize));
      }
      return sizes.length > 0 ? Math.min(...sizes) : 0;
    });
    expect(minFontSize).toBeGreaterThanOrEqual(13);
  }
});

test("moves a card between columns of the same lane by drag and drop", async ({ page, request }) => {
  const title = `Board drag ${randomUUID()}`;
  await createCard(request, title, "Drag and drop body");

  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/dashboard/board");

  const todoSection = page.getByRole("region", { name: /^TODO/ }).filter({ has: page.getByText(title) });
  await expect(todoSection.getByText(title)).toBeVisible({ timeout: 20_000 });
  const lane = todoSection.locator("xpath=..");
  const inProgressSection = lane.getByRole("region", { name: /^IN PROGRESS/ });

  await todoSection.getByRole("link", { name: new RegExp(title) }).dragTo(inProgressSection);
  const movedInProgress = page.getByRole("region", { name: /^IN PROGRESS/ }).filter({ has: page.getByText(title) });
  await expect(movedInProgress.getByText(title)).toBeVisible({ timeout: 20_000 });
});
