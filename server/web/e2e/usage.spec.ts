import { expect, test } from "@playwright/test";

const parseCount = (text: string | null) => Number((text ?? "").replaceAll(",", "").trim());

test("usage view shows disabled providers, switches day windows, and updates seeded token tables", async ({ page }) => {
  await page.goto("/dashboard/usage");

  const strip = page.getByRole("region", { name: "Quota summary" });
  await expect(strip).toBeVisible();
  for (const label of ["Claude", "Codex", "Antigravity"]) {
    await expect(strip.getByRole("button", { name: new RegExp(`^${label}\\b`) })).toContainText("Disabled");
  }

  const quotas = page.getByRole("region", { name: "Provider quotas" });
  for (const label of ["Claude", "Codex", "Antigravity"]) {
    const card = quotas.getByRole("article", { name: `${label} quota` });
    await expect(card).toContainText("Disabled");
    await expect(card).toContainText("Quota probes are off");
  }

  const tokens = page.getByRole("region", { name: "Token usage" });
  const windowSelect = tokens.getByRole("combobox", { name: "Time window" });
  await expect(windowSelect).toHaveText("7 days");

  const backendTable = tokens.getByRole("table", { name: "Tokens by backend" });
  const claudeRow = backendTable.locator("tbody tr", { hasText: "claude" });
  await expect(claudeRow).toBeVisible();
  expect(parseCount(await claudeRow.locator("td").nth(1).textContent())).toBeGreaterThanOrEqual(101);
  await expect(claudeRow.locator("td").nth(2)).toHaveText("7,070");
  await expect(claudeRow.locator("td").nth(3)).toHaveText("5,050");

  await windowSelect.click();
  await page.getByRole("option", { name: "30 days" }).click();
  await expect(page).toHaveURL(/\/dashboard\/usage\?days=30$/);
  await expect(windowSelect).toHaveText("30 days");

  await expect(claudeRow.locator("td").nth(2)).toHaveText("7,140");
  await expect(claudeRow.locator("td").nth(3)).toHaveText("5,100");
  expect(parseCount(await claudeRow.locator("td").nth(1).textContent())).toBeGreaterThanOrEqual(102);

  await tokens.getByRole("tab", { name: "By model" }).click();
  const modelRow = tokens.getByRole("table", { name: "Tokens by model" }).locator("tbody tr", { hasText: "e2e" });
  await expect(modelRow.locator("td").nth(2)).toHaveText("7,140");
  await expect(modelRow.locator("td").nth(3)).toHaveText("5,100");

  await tokens.getByRole("tab", { name: "By target" }).click();
  const targetRow = tokens.getByRole("table", { name: "Tokens by target" }).locator("tbody tr", { hasText: "e2e" });
  await expect(targetRow.locator("td").nth(2)).toHaveText("7,140");
  await expect(targetRow.locator("td").nth(3)).toHaveText("5,100");

  await page.goto("/dashboard/usage?days=30");
  await expect(tokens.getByRole("combobox", { name: "Time window" })).toHaveText("30 days");
  await expect(backendTable.locator("tbody tr", { hasText: "claude" }).locator("td").nth(3)).toHaveText("5,100");
});

test("header navigation switches between Console and Usage and shares one quota poll", async ({ page }) => {
  let quotaCalls = 0;
  await page.route(/\/dashboard\/api\/quotas(\?.*)?$/, async (route) => {
    quotaCalls += 1;
    await route.fulfill({
      json: {
        probing: true,
        providers: [
          {
            id: "claude",
            label: "Claude",
            status: "ok",
            stale: false,
            fetched_at: "2026-12-08T10:00:00+00:00",
            hint: null,
            windows: [
              { id: "five_hour", label: "5h", used_percent: 22, window_minutes: 300, resets_at: "2099-01-01T12:00:00+00:00" },
              { id: "seven_day", label: "weekly", used_percent: 68, window_minutes: 10080, resets_at: "2099-01-05T12:00:00+00:00" },
            ],
          },
          {
            id: "codex",
            label: "Codex",
            status: "error",
            stale: true,
            fetched_at: "2026-12-08T09:45:00+00:00",
            hint: "HTTP 429",
            windows: [{ id: "primary", label: "5h", used_percent: 45, window_minutes: 300, resets_at: "2099-01-01T11:30:00+00:00" }],
          },
          {
            id: "antigravity",
            label: "Antigravity",
            status: "unavailable",
            stale: false,
            fetched_at: null,
            hint: "Start Antigravity",
            windows: [],
          },
        ],
      },
    });
  });

  await page.goto("/dashboard/");
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();

  const strip = page.getByRole("region", { name: "Quota summary" });
  const claudeTrigger = strip.getByRole("button", { name: /^Claude\b/ });
  await expect(claudeTrigger).toContainText("68%");
  await expect(strip.getByRole("progressbar", { name: "Claude quota" })).toHaveAttribute("aria-valuenow", "68");
  await claudeTrigger.focus();
  const tooltip = page.getByRole("tooltip");
  await expect(tooltip).toContainText("5h");
  await expect(tooltip).toContainText("22%");
  await expect(tooltip).toContainText("weekly");
  await expect(tooltip).toContainText("68%");

  const nav = page.getByRole("navigation", { name: "Dashboard" });
  await nav.getByRole("link", { name: "Usage" }).click();
  await expect(page).toHaveURL(/\/dashboard\/usage$/);
  await expect(page.getByRole("region", { name: "Usage", exact: true })).toBeVisible();
  await expect(strip).toBeVisible();

  const codexCard = page.getByRole("article", { name: "Codex quota" });
  await expect(codexCard).toHaveAttribute("data-stale", "true");
  await expect(codexCard).toContainText("2026-12-08T09:45:00+00:00");
  await expect(codexCard).toContainText("HTTP 429");
  expect(quotaCalls).toBe(1);

  await nav.getByRole("link", { name: "Console" }).click();
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(strip).toBeVisible();
  expect(quotaCalls).toBe(1);
});
