import { expect, test } from "@playwright/test";

test("usage view shows disabled providers in the header strip and cards and links to Insights", async ({ page }) => {
  await page.goto("/dashboard/usage");

  await expect(page.getByRole("heading", { level: 1, name: "Usage" })).toBeVisible();
  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Usage" })).toHaveAttribute("aria-current", "page");

  const strip = page.getByRole("banner").getByRole("region", { name: "Quota summary" });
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

  await expect(page.getByRole("table")).toHaveCount(0);
  await expect(page.getByRole("combobox", { name: "Time window" })).toHaveCount(0);

  const main = page.getByRole("main");
  await expect(main).toContainText("Token usage by model, backend, and target is on Insights.");
  await main.getByRole("link", { name: "Insights" }).click();
  await expect(page).toHaveURL(/\/dashboard\/insights$/);
  await expect(page.getByRole("heading", { level: 1, name: "Insights" })).toBeVisible();
});

test("views navigation switches between Jobs and Usage and shares one quota poll", async ({ page }) => {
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

  await page.goto("/dashboard/jobs");
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();

  const banner = page.getByRole("banner");
  const strip = banner.getByRole("region", { name: "Quota summary" });
  const claudeTrigger = strip.getByRole("button", { name: /^Claude\b/ });
  await expect(claudeTrigger).toContainText("68%");
  await expect(strip.getByRole("progressbar", { name: "Claude quota" })).toHaveAttribute("aria-valuenow", "68");
  await claudeTrigger.focus();
  const tooltip = page.getByRole("tooltip");
  await expect(tooltip).toContainText("5h");
  await expect(tooltip).toContainText("22%");
  await expect(tooltip).toContainText("weekly");
  await expect(tooltip).toContainText("68%");

  const nav = page.getByRole("navigation", { name: "Views" });
  await nav.getByRole("link", { name: "Usage" }).click();
  await expect(page).toHaveURL(/\/dashboard\/usage$/);
  await expect(page.getByRole("heading", { level: 1, name: "Usage" })).toBeVisible();
  await expect(strip).toBeVisible();

  const codexCard = page.getByRole("article", { name: "Codex quota" });
  await expect(codexCard).toHaveAttribute("data-stale", "true");
  await expect(codexCard).toContainText("2026-12-08T09:45:00+00:00");
  await expect(codexCard).toContainText("HTTP 429");
  expect(quotaCalls).toBe(1);

  await nav.getByRole("link", { name: "Jobs" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(strip).toBeVisible();
  expect(quotaCalls).toBe(1);
});
