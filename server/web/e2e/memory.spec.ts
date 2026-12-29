import { expect, test } from "@playwright/test";

test("the Memory page lists, finds, and unfolds the seeded entries", async ({ page }) => {
  await page.goto("/dashboard/");
  await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Memory" }).click();
  await expect(page).toHaveURL(/\/dashboard\/memory$/);
  await expect(page.getByRole("heading", { level: 1, name: "Memory" })).toBeVisible();
  const global = page.getByRole("region", { name: "Global", exact: true });
  await expect(global.getByRole("listitem")).toHaveCount(2);
  await expect(global.getByRole("listitem").first()).toContainText("Pinned");
  await expect(global.getByRole("listitem").last()).toContainText("Not shown to sessions");
  await global.getByRole("button", { name: "Superseded (1)" }).click();
  await expect(global.getByText("Write long reports")).toBeVisible();

  await page.getByRole("textbox", { name: "Search memory" }).fill("sqlite");
  await expect(global).toHaveCount(0);
  await expect(page.getByRole("region", { name: "/work/e2e-memory" })).toContainText("Keep SQLite as the only store");
});

test("the Memory page and the navigation fit a narrow screen", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 720 });
  await page.goto("/dashboard/memory");
  await expect(page.getByRole("region", { name: "Global", exact: true })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0);
});
