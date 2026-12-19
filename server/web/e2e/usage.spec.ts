import { expect, test } from "@playwright/test";

test("Overview Quotas row shows disabled providers in the header strip and cards without a link to a removed view", async ({ page }) => {
  await page.goto("/dashboard/");

  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");

  const strip = page.getByRole("banner").getByRole("region", { name: "Quota summary" });
  await expect(strip).toBeVisible();
  for (const label of ["Claude", "Codex", "Antigravity"]) {
    await expect(strip.getByRole("button", { name: new RegExp(`^${label}\\b`) })).toContainText("Disabled");
  }

  const row = page.getByRole("region", { name: "Quotas", exact: true });
  const quotas = row.getByRole("region", { name: "Provider quotas" });
  for (const label of ["Claude", "Codex", "Antigravity"]) {
    const card = quotas.getByRole("article", { name: `${label} quota` });
    await expect(card).toContainText("Disabled");
    await expect(card).toContainText("Quota probes are off");
  }

  await expect(row.getByRole("link")).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Open Usage" })).toHaveCount(0);
});

test("views navigation switches between Jobs and Overview and shares one quota poll", async ({ page }) => {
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
            hint: "agy usage timed out",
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
  await expect(claudeTrigger).toContainText("5h 22% used");
  const claudeBar = strip.getByRole("progressbar", { name: "Claude quota" });
  await expect(claudeBar).toHaveAttribute("aria-valuenow", "22");
  await expect(claudeBar).toHaveAttribute("aria-valuetext", "5h 22% used");
  await claudeTrigger.focus();
  const tooltip = page.getByRole("tooltip");
  await expect(tooltip).toContainText("5h");
  await expect(tooltip).toContainText("22% used");
  await expect(tooltip).toContainText("weekly");
  await expect(tooltip).toContainText("68% used");

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link")).toHaveText(["Overview", "Jobs", "Boards"]);
  await nav.getByRole("link", { name: "Overview" }).click();
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  await expect(strip).toBeVisible();

  const claudeCard = page.getByRole("article", { name: "Claude quota" });
  await expect(claudeCard).toContainText("22% used");
  await expect(claudeCard).toContainText("68% used");

  const codexCard = page.getByRole("article", { name: "Codex quota" });
  await expect(codexCard).toHaveAttribute("data-stale", "true");
  await expect(codexCard).toContainText("45% used");
  await expect(codexCard).toContainText("2026-12-08T09:45:00+00:00");
  await expect(codexCard).toContainText("HTTP 429");

  const agyCard = page.getByRole("article", { name: "Antigravity quota" });
  await expect(agyCard).toContainText("agy usage timed out");
  expect(quotaCalls).toBe(1);

  await nav.getByRole("link", { name: "Jobs" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(strip).toBeVisible();
  expect(quotaCalls).toBe(1);
});

test("Overview Quotas row Refresh button requests refresh=1 and updates cards and header strip", async ({ page }) => {
  const seenUrls: string[] = [];
  let releaseRefresh!: () => void;
  const refreshPending = new Promise<void>((resolve) => {
    releaseRefresh = resolve;
  });

  await page.route(/\/dashboard\/api\/quotas(\?.*)?$/, async (route) => {
    const url = new URL(route.request().url());
    seenUrls.push(`${url.pathname}${url.search}`);
    if (url.searchParams.get("refresh") === "1") {
      await refreshPending;
      await route.fulfill({
        json: {
          probing: true,
          providers: [
            {
              id: "claude",
              label: "Claude",
              status: "ok",
              stale: false,
              fetched_at: "2026-12-08T10:05:00+00:00",
              hint: null,
              windows: [{ id: "five_hour", label: "5h", used_percent: 55, window_minutes: 300, resets_at: "2099-01-01T12:00:00+00:00" }],
            },
          ],
        },
      });
      return;
    }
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
            windows: [{ id: "five_hour", label: "5h", used_percent: 22, window_minutes: 300, resets_at: "2099-01-01T12:00:00+00:00" }],
          },
        ],
      },
    });
  });

  await page.goto("/dashboard/");

  const strip = page.getByRole("banner").getByRole("region", { name: "Quota summary" });
  const claudeCard = page.getByRole("article", { name: "Claude quota" });
  await expect(claudeCard).toContainText("22% used");
  await expect(strip.getByRole("button", { name: /^Claude\b/ })).toContainText("22% used");

  const refreshButton = page.getByRole("button", { name: "Refresh quotas" });
  await expect(refreshButton).toBeEnabled();
  await refreshButton.click();

  await expect(refreshButton).toHaveAttribute("aria-disabled", "true");
  await expect(refreshButton).toBeFocused();
  releaseRefresh();

  await expect(refreshButton).not.toHaveAttribute("aria-disabled");
  await expect(claudeCard).toContainText("55% used");
  await expect(claudeCard.getByRole("progressbar", { name: "Claude 5h quota" })).toHaveAttribute("aria-valuenow", "55");
  await expect(strip.getByRole("button", { name: /^Claude\b/ })).toContainText("55% used");
  expect(seenUrls).toEqual(["/dashboard/api/quotas", "/dashboard/api/quotas?refresh=1"]);
});
