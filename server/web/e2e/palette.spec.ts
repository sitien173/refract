import { expect, test } from "@playwright/test";
import { openedJob } from "./helpers";

test("the palette opens with Ctrl+K, searches, navigates, and closes with Escape", async ({ page }) => {
  await page.goto("/dashboard/jobs");
  const dialog = page.getByRole("dialog", { name: "Command palette" });
  const input = dialog.getByRole("combobox");
  await expect(page.getByRole("navigation", { name: "Jobs" }).getByText("Seeded dashboard job 100", { exact: true })).toBeVisible();

  await page.keyboard.press("Control+k");
  await expect(input).toBeFocused();
  await expect(dialog.getByRole("option")).toHaveText(["Overview", "Jobs", "Boards", "Memory", "e2e-board"]);
  await page.keyboard.press("Control+k");
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await page.keyboard.press("Meta+k");
  await input.fill("job 100");
  await expect(dialog.getByRole("option").first()).toHaveText("Seeded dashboard job 100");
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect(openedJob(page, "e2e-seed-100")).toBeVisible();

  await page.keyboard.press("Control+k");
  await input.fill("no such thing");
  await expect(dialog.getByRole("option")).toHaveText(['Search all jobs for "no such thing" by ID, project, state, agent, target, or session']);
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/dashboard\/jobs\?q=no%20such%20thing$/);
});

test("the trigger opens the palette, gets the focus back, and fits a 390 px screen", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/dashboard/");
  const trigger = page.getByRole("button", { name: "Open command palette" });
  await expect(trigger.getByText("Ctrl+K")).toBeHidden();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);

  await trigger.click();
  const dialog = page.getByRole("dialog", { name: "Command palette" });
  await expect(dialog).toBeVisible();
  const box = await dialog.boundingBox();
  expect(box?.x).toBeGreaterThanOrEqual(0);
  expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(390);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(trigger).toBeFocused();
});
