import { expect, test } from "@playwright/test";
import { jobState, submitJob } from "./helpers";

test("overview loads seeded data without fetching jobs, opens the filtered console from a tile, and redirects legacy filtered URLs", async ({ page }) => {
  const jobListRequests: string[] = [];
  page.on("request", (request) => {
    const pathname = new URL(request.url()).pathname;
    if (pathname === "/dashboard/api/jobs") {
      jobListRequests.push(request.url());
    }
  });

  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");

  const summary = page.getByRole("region", { name: "Status summary" });
  const tiles = summary.getByRole("link");
  await expect(tiles).toHaveCount(4);
  await expect(tiles.nth(0)).toHaveAttribute("data-tone", "neutral");
  await expect(tiles.nth(0)).toContainText("Healthy");
  await expect(tiles.nth(1)).toContainText("Needs you");
  await expect(tiles.nth(2)).toContainText("Running");
  await expect(tiles.nth(3)).toContainText("Last 7 days");

  await expect(page.getByRole("region", { name: "Now running" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Needs attention" })).toBeVisible();

  const targetsRegion = page.getByRole("region", { name: "Targets" });
  await expect(targetsRegion.getByRole("heading", { level: 3, name: "claude · 2 targets · 2 healthy" })).toBeVisible();
  await expect(targetsRegion.getByRole("link", { name: /e2e-next/ })).toHaveAttribute("href", "/dashboard/jobs?target=e2e-next");

  const usageRegion = page.getByRole("region", { name: "Usage, last 7 days" });
  await expect(usageRegion.getByRole("group", { name: /^Daily jobs finished/ })).toBeVisible();
  await expect(usageRegion.getByRole("link", { name: "View insights" })).toHaveAttribute("href", "/dashboard/insights?days=7");

  expect(jobListRequests).toEqual([]);

  await tiles.nth(2).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs\?state=(running|queued)$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(nav.getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
  expect(jobListRequests.length).toBeGreaterThan(0);

  await page.goto("/dashboard/?state=failed");
  await expect(page).toHaveURL(/\/dashboard\/jobs\?state=failed$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Filter by state" })).toContainText("failed");

  await page.goto("/dashboard/unknown-view");
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
});

test("overview surfaces a live pending question under Needs attention and links directly to the job", async ({ page, request }) => {
  const question = "Should the overview test proceed?";
  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");
  await expect(page.getByRole("region", { name: "Now running" })).toBeVisible();

  const jobId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  try {
    const summary = page.getByRole("region", { name: "Status summary" });
    const needsYouTile = summary.getByRole("link").nth(1);
    await expect(needsYouTile).toHaveAttribute("data-tone", "warning", { timeout: 20_000 });
    await expect(needsYouTile).toContainText("Action needed");

    const needsAttention = page.getByRole("region", { name: "Needs attention" });
    const questionLink = needsAttention.getByRole("link", { name: new RegExp(question) });
    await expect(questionLink).toBeVisible({ timeout: 20_000 });
    await expect(questionLink).toContainText("Pending question");
    await expect(questionLink).toHaveAttribute("href", `/dashboard/jobs/${encodeURIComponent(jobId)}`);

    const nowRunning = page.getByRole("region", { name: "Now running" });
    await expect(nowRunning.getByRole("link", { name: new RegExp(jobId) })).toBeVisible();

    await questionLink.click();
    await expect(page).toHaveURL(new RegExp(`/dashboard/jobs/${encodeURIComponent(jobId)}$`));
    await page.getByRole("button", { name: "Answer question" }).click();
    await expect(page.getByText(question)).toBeVisible();
    await page.getByLabel("Your answer").fill("overview e2e answer");
    await page.getByRole("button", { name: "Send answer" }).click();
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("succeeded");
  } finally {
    const state = await jobState(request, jobId).catch(() => "succeeded");
    if (state === "running" || state === "queued") {
      await request.post(`/dashboard/api/jobs/${encodeURIComponent(jobId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
      await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).not.toMatch(/^(running|queued)$/);
    }
  }
});

test("navigates between Jobs and Targets, shows Live status, and skips the job list query on Targets", async ({ page }) => {
  const jobListRequests: string[] = [];
  page.on("request", (request) => {
    const pathname = new URL(request.url()).pathname;
    if (pathname === "/dashboard/api/jobs") {
      jobListRequests.push(request.url());
    }
  });

  await page.goto("/dashboard/targets");
  await expect(page.getByRole("heading", { level: 1, name: "Targets" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Targets" })).toHaveAttribute("aria-current", "page");
  await expect(nav.getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current", "page");

  await expect(page.getByText(/Configuration is valid/)).toBeVisible();
  await expect(page.getByRole("article")).toHaveCount(0);
  await expect(page.getByText("2 targets, 2 healthy")).toBeVisible();

  const table = page.getByRole("table", { name: "Targets" });
  await expect(table).toBeVisible();
  const headers = table.getByRole("columnheader");
  await expect(headers).toHaveText(["Target", "Backend", "Model", "Health", "Breaker", "Active / Max", "Cooldown (s)", "Open until", "Probing"]);

  const bodyRows = table.locator("tbody tr");
  await expect(bodyRows).toHaveCount(2);
  await expect(bodyRows.first().getByRole("rowheader")).toHaveText("e2e");
  const firstCells = bodyRows.first().getByRole("cell");
  await expect(firstCells.nth(0)).toHaveText("claude");
  await expect(firstCells.nth(2)).toHaveText("Healthy");
  await expect(firstCells.nth(3)).toHaveText("closed");
  await expect(firstCells.nth(4)).toHaveText(/[01]\/1/);
  await expect(firstCells.nth(5)).toHaveText("60");
  await expect(firstCells.nth(6)).toHaveText("-");
  await expect(firstCells.nth(7)).toHaveText("No");
  await expect(bodyRows.nth(1).getByRole("rowheader")).toHaveText("e2e-next");

  expect(jobListRequests).toEqual([]);

  await nav.getByRole("link", { name: "Jobs" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(nav.getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(page.getByText("consult · e2e-seed-100")).toBeVisible();
  expect(jobListRequests.length).toBeGreaterThan(0);

  await nav.getByRole("link", { name: "Targets" }).click();
  await expect(page).toHaveURL(/\/dashboard\/targets$/);
  await expect(page.getByRole("heading", { level: 1, name: "Targets" })).toBeVisible();

  await page.goBack();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();

  await page.goForward();
  await expect(page).toHaveURL(/\/dashboard\/targets$/);
  await expect(page.getByRole("heading", { level: 1, name: "Targets" })).toBeVisible();

  await page.getByRole("button", { name: "Back to console" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
});

test("sorts unhealthy and open-breaker targets first and displays invalid config errors", async ({ page }) => {
  await page.route("**/dashboard/api/targets", async (route) => {
    await route.fulfill({
      json: {
        targets: [
          {
            id: "anthropic-ok",
            model: "claude-sonnet",
            backend: "anthropic",
            max_concurrency: 2,
            active: 0,
            healthy: true,
            circuit_open_until: "",
            breaker_state: "closed",
            cooldown_s: 0,
            probing: false,
          },
          {
            id: "codex-ok",
            model: "gpt-5",
            backend: "codex",
            max_concurrency: 2,
            active: 0,
            healthy: true,
            circuit_open_until: "",
            breaker_state: "closed",
            cooldown_s: 0,
            probing: false,
          },
          {
            id: "anthropic-half",
            model: "claude-haiku",
            backend: "anthropic",
            max_concurrency: 2,
            active: 1,
            healthy: true,
            circuit_open_until: "",
            breaker_state: "half_open",
            cooldown_s: 15,
            probing: true,
          },
          {
            id: "codex-open",
            model: "gpt-5",
            backend: "codex",
            max_concurrency: 2,
            active: 0,
            healthy: false,
            circuit_open_until: "2026-12-08T12:00:00Z",
            breaker_state: "open",
            cooldown_s: 60,
            probing: false,
          },
        ],
        config: {
          attempted_at: "2026-12-08T11:00:00Z",
          successful_at: "",
          source_path: "/tmp/refract.toml",
          modification_time: "",
          revision: "r2",
          valid: false,
          latest_error: "Broken TOML at line 4",
          last_known_good_revision: "r1",
        },
      },
    });
  });

  await page.goto("/dashboard/targets");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Configuration error");
  await expect(alert).toContainText("Broken TOML at line 4");

  await expect(page.getByRole("article")).toHaveCount(0);
  await expect(page.getByText("4 targets, 3 healthy")).toBeVisible();

  const table = page.getByRole("table", { name: "Targets" });
  const rows = table.locator("tbody tr");
  await expect(rows).toHaveCount(4);
  await expect(rows.locator('th[scope="row"]')).toHaveText(["codex-open", "anthropic-half", "anthropic-ok", "codex-ok"]);

  const openRow = rows.nth(0);
  await expect(openRow).toHaveAttribute("data-attention", "error");
  const openBorder = await openRow.evaluate((el) => {
    const style = getComputedStyle(el);
    return { width: style.borderLeftWidth, color: style.borderLeftColor };
  });
  expect(openBorder.width).toBe("4px");
  expect(openBorder.color).toBe("rgb(215, 0, 21)");
  await expect(openRow.getByRole("cell").nth(2)).toHaveText("Unhealthy");
  await expect(openRow.getByRole("cell").nth(3)).toHaveText("open");
  await expect(openRow.getByRole("cell").nth(5)).toHaveText("60");
  await expect(openRow.locator('time[datetime="2026-12-08T12:00:00Z"]')).toBeVisible();

  const halfRow = rows.nth(1);
  await expect(halfRow).toHaveAttribute("data-attention", "warning");
  const halfBorder = await halfRow.evaluate((el) => {
    const style = getComputedStyle(el);
    return { width: style.borderLeftWidth, color: style.borderLeftColor };
  });
  expect(halfBorder.width).toBe("4px");
  expect(halfBorder.color).toBe("rgb(178, 80, 0)");
  await expect(halfRow.getByRole("cell").nth(3)).toHaveText("half open");
  await expect(halfRow.getByRole("cell").nth(7)).toHaveText("Yes");

  // Table wrapper scrolls horizontally on a narrow window.
  await page.setViewportSize({ width: 480, height: 800 });
  const scrollMetrics = await table.evaluate((el) => {
    const wrapper = el.parentElement as HTMLElement;
    return { scrollWidth: wrapper.scrollWidth, clientWidth: wrapper.clientWidth };
  });
  expect(scrollMetrics.scrollWidth).toBeGreaterThan(scrollMetrics.clientWidth);
});

test("keeps the Targets table header sticky while scrolling inside the table wrapper", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 600 });
  await page.route("**/dashboard/api/targets", async (route) => {
    const targets = Array.from({ length: 40 }, (_, index) => ({
      id: `target-${String(index).padStart(2, "0")}`,
      model: "gpt-5",
      backend: "codex",
      max_concurrency: 2,
      active: 0,
      healthy: true,
      circuit_open_until: "",
      breaker_state: "closed",
      cooldown_s: 60,
      probing: false,
    }));
    await route.fulfill({
      json: {
        targets,
        config: {
          attempted_at: "2026-12-08T11:00:00Z",
          successful_at: "2026-12-08T11:00:00Z",
          source_path: "/tmp/refract.toml",
          modification_time: "",
          revision: "r1",
          valid: true,
          latest_error: "",
          last_known_good_revision: "r1",
        },
      },
    });
  });

  await page.goto("/dashboard/targets");
  await expect(page.getByRole("heading", { level: 2, name: "Target list" })).toBeVisible();
  await expect(page.getByText("40 targets, 40 healthy")).toBeVisible();

  const table = page.getByRole("table", { name: "Targets" });
  const stickyMetrics = await table.evaluate((el) => {
    const wrapper = el.parentElement as HTMLElement;
    const headerRow = el.querySelector("thead tr") as HTMLElement;
    wrapper.scrollTop = 600;
    return {
      scrollHeight: wrapper.scrollHeight,
      clientHeight: wrapper.clientHeight,
      scrollTop: wrapper.scrollTop,
      headerTop: headerRow.getBoundingClientRect().top,
      wrapperTop: wrapper.getBoundingClientRect().top,
    };
  });
  expect(stickyMetrics.scrollHeight).toBeGreaterThan(stickyMetrics.clientHeight);
  expect(stickyMetrics.scrollTop).toBeGreaterThan(0);
  expect(Math.abs(stickyMetrics.headerTop - stickyMetrics.wrapperTop)).toBeLessThanOrEqual(1);
});

test("shows Reconnecting when the server event stream fails", async ({ page }) => {
  await page.route("**/dashboard/api/events", async (route) => {
    await route.fulfill({ status: 503, body: "unavailable" });
  });

  await page.goto("/dashboard/jobs");
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Reconnecting");
});

function formatFixed(value: number, digits: number): string {
  const rounded = value.toFixed(digits);
  const exact = value.toFixed(100);
  const cut = exact.indexOf(".") + 1 + digits;
  const isTie = exact[cut] === "5" && /^0*$/.test(exact.slice(cut + 1));
  if (!isTie || Number(rounded[rounded.length - 1]) % 2 === 0) return rounded;
  return exact.slice(0, digits === 0 ? cut - 1 : cut);
}

test("insights shows seeded metrics matching /dashboard/api/stats, switches windows with URL updates, and skips job list requests", async ({ page }) => {
  const jobListRequests: string[] = [];
  page.on("request", (request) => {
    const pathname = new URL(request.url()).pathname;
    if (pathname === "/dashboard/api/jobs") {
      jobListRequests.push(request.url());
    }
  });

  const stats7Promise = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return url.pathname === "/dashboard/api/stats" && url.searchParams.get("days") === "7" && response.status() === 200;
  });

  await page.goto("/dashboard/insights");
  const stats7Response = await stats7Promise;
  const expectedOffset = await page.evaluate(() => -new Date().getTimezoneOffset() || 0);
  expect(new URL(stats7Response.url()).searchParams.get("tz_offset_minutes")).toBe(String(expectedOffset));

  const stats7 = (await stats7Response.json()) as {
    work_delegated: { worker_hours: number; success_rate: number };
    failover_saves: { skipped_targets: number; retries: number };
    tokens: { total: { cache_hit_ratio: number } };
  };

  await expect(page.getByRole("heading", { level: 1, name: "Insights" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link", { name: "Insights" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "true");

  const kpiValue = (label: string) => page.locator("dt", { hasText: new RegExp(`^${label}$`) }).locator("xpath=following-sibling::dd");
  await expect(kpiValue("Success rate")).toHaveText(`${formatFixed(stats7.work_delegated.success_rate * 100, 1)}%`);
  await expect(kpiValue("Worker hours")).toHaveText(formatFixed(stats7.work_delegated.worker_hours, 2));
  await expect(kpiValue("Cache hit ratio")).toHaveText(`${formatFixed(stats7.tokens.total.cache_hit_ratio * 100, 1)}%`);
  await expect(kpiValue("Failover saves")).toHaveText((stats7.failover_saves.skipped_targets + stats7.failover_saves.retries).toLocaleString());

  await expect(page.getByRole("group", { name: /^Daily jobs finished/ })).toBeVisible();
  const breakdownTable = page.getByRole("table", { name: "Jobs by profile, agent, target, and state" });
  const seededJobs = breakdownTable
    .getByRole("row")
    .filter({ has: page.getByRole("cell", { name: "seed", exact: true }) })
    .getByRole("cell")
    .last();
  await expect(seededJobs).toHaveText("101");

  for (const tableName of ["Tokens by model", "Tokens by backend", "Tokens by target"]) {
    await expect(page.getByRole("table", { name: tableName })).toBeVisible();
  }
  await expect(page.getByRole("table", { name: "Tokens by model" }).getByRole("row", { name: /^e2e / })).toBeVisible();

  const initialAttempts = async () => Number(((await kpiValue("Initial attempts").textContent()) ?? "").replace(/,/g, ""));
  const initialIn7Days = await initialAttempts();

  // e2e-metric-old is 20 days old: outside 7 days and inside 30 and 365 days.
  await page.getByRole("button", { name: "30 days" }).click();
  await expect(page).toHaveURL(/\/dashboard\/insights\?days=30$/);
  await expect(page.getByRole("button", { name: "30 days" })).toHaveAttribute("aria-pressed", "true");
  await expect(seededJobs).toHaveText("102");
  await expect.poll(initialAttempts).toBeGreaterThanOrEqual(initialIn7Days + 1);

  await page.getByRole("button", { name: "365 days" }).click();
  await expect(page).toHaveURL(/\/dashboard\/insights\?days=365$/);
  await expect(page.getByRole("button", { name: "365 days" })).toHaveAttribute("aria-pressed", "true");
  await expect(seededJobs).toHaveText("102");

  await page.getByRole("button", { name: "1 day" }).click();
  await expect(page).toHaveURL(/\/dashboard\/insights\?days=1$/);
  await expect(page.getByRole("button", { name: "1 day" })).toHaveAttribute("aria-pressed", "true");
  await expect(seededJobs).toHaveText("101");

  await page.getByRole("button", { name: "7 days" }).click();
  await expect(page).toHaveURL(/\/dashboard\/insights\?days=7$/);
  await expect(page.getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "true");
  await expect(seededJobs).toHaveText("101");

  expect(jobListRequests).toEqual([]);

  await nav.getByRole("link", { name: "Targets" }).click();
  await expect(page).toHaveURL(/\/dashboard\/targets$/);
  await expect(page.getByRole("heading", { level: 1, name: "Targets" })).toBeVisible();

  await nav.getByRole("link", { name: "Insights" }).click();
  await expect(page).toHaveURL(/\/dashboard\/insights$/);
  await expect(page.getByRole("heading", { level: 1, name: "Insights" })).toBeVisible();

  await page.getByRole("button", { name: "Back to console" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
});

test("insights falls back to 7 days on unknown days query and shows empty-state KPIs when stats are empty", async ({ page }) => {
  const requestedDays: string[] = [];
  await page.route("**/dashboard/api/stats**", async (route) => {
    const url = new URL(route.request().url());
    requestedDays.push(url.searchParams.get("days") ?? "");
    await route.fulfill({
      json: {
        days: 7,
        work_delegated: { by_agent: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
        failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
        tokens: {
          total: { input: 0, uncached_input: 0, output: 0, cache_read: 0, cache_write: 0, jobs: 0, cache_hit_ratio: 0 },
          by_backend: {},
          by_model: {},
          by_target: {},
        },
      },
    });
  });

  await page.goto("/dashboard/insights?days=bogus");
  await expect(page.getByRole("button", { name: "7 days" })).toHaveAttribute("aria-pressed", "true");
  expect(requestedDays).toContain("7");

  const kpiValue = (label: string) => page.locator("dt", { hasText: new RegExp(`^${label}$`) }).locator("xpath=following-sibling::dd");
  await expect(kpiValue("Success rate")).toHaveText("No finished jobs");
  await expect(kpiValue("Cache hit ratio")).toHaveText("No token data");
  await expect(page.getByText("No token usage in this window.")).toBeVisible();
});

test("opens the Attempts tab of a seeded job by click and by ?tab=attempts deep link", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-100");
  await expect(page.getByRole("heading", { name: "Job e2e-seed-100" })).toBeVisible();

  const seededRow = page.getByRole("button", { name: /^consult · e2e-seed-100\s+/ });
  await expect(seededRow).toContainText("succeeded");
  await expect(seededRow).toContainText(/ago|now|second|minute|hour|day/);

  await page.getByRole("tab", { name: "Attempts" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs\/e2e-seed-100\?tab=attempts$/);
  await expect(page.getByRole("tab", { name: "Attempts" })).toHaveAttribute("aria-selected", "true");

  const panel = page.getByRole("tabpanel", { name: "Attempts" });
  const chainItems = panel.getByRole("list", { name: "Failover chain" }).getByRole("listitem");
  await expect(chainItems).toHaveCount(1);
  await expect(chainItems.first()).toContainText("initial: e2e");

  const table = panel.getByRole("table", { name: "Job attempts" });
  const firstRowCells = table.getByRole("row").nth(1).getByRole("cell");
  await expect(firstRowCells.nth(0)).toHaveText("1");
  await expect(firstRowCells.nth(1)).toHaveText("initial");
  await expect(firstRowCells.nth(2)).toHaveText("e2e");
  await expect(firstRowCells.nth(3)).toHaveText("claude");
  await expect(firstRowCells.nth(4)).toHaveText("e2e");
  await expect(firstRowCells.nth(5)).toHaveText("succeeded");
  await expect(firstRowCells.nth(8)).toHaveText("1.0 s");
  await expect(firstRowCells.nth(9)).toHaveText("100");
  await expect(firstRowCells.nth(10)).toHaveText("50");
  await expect(firstRowCells.nth(11)).toHaveText("20");
  await expect(firstRowCells.nth(12)).toHaveText("10");
  await expect(firstRowCells.nth(13)).toHaveText("No");

  await page.goto("/dashboard/jobs/e2e-seed-100?tab=attempts");
  await expect(page.getByRole("tab", { name: "Attempts" })).toHaveAttribute("aria-selected", "true");
  await expect(page.getByRole("tabpanel", { name: "Attempts" }).getByRole("table", { name: "Job attempts" })).toBeVisible();
});

test("displays a failover chain in Attempts and failure_kind with state badges in the job list", async ({ page }) => {
  const fiveMinutesAgo = new Date(Date.now() - 5 * 60_000).toISOString();
  const failedSummary = {
    id: "e2e-failover-001",
    state: "failed",
    project_id: "e2e-project",
    project_root: "/tmp/e2e-project",
    agent: "consult",
    profile: "e2e",
    target: "secondary",
    session: "failover-1",
    from_job: "",
    failure_kind: "timeout",
    created_at: fiveMinutesAgo,
    updated_at: fiveMinutesAgo,
  };
  await page.route("**/dashboard/api/jobs", async (route) => {
    if (route.request().method() !== "GET") return route.continue();
    await route.fulfill({
      json: {
        jobs: [failedSummary],
        next_cursor: null,
        options: { states: ["failed"], projects: [{ id: "e2e-project", root: "/tmp/e2e-project" }], agents: ["consult"], targets: ["secondary"] },
      },
    });
  });
  await page.route("**/dashboard/api/jobs/e2e-failover-001", async (route) => {
    await route.fulfill({
      json: {
        ...failedSummary,
        started_at: fiveMinutesAgo,
        finished_at: fiveMinutesAgo,
        prompt: "Test failover prompt",
        result: { text: null, error: "timed out", failure_kind: "timeout", model: "gpt-5", duration_ms: 4500, tokens: {} },
        pending_question: null,
        steps: null,
        attempts: [
          {
            seq: 1,
            reason: "initial",
            target: "primary",
            backend: "claude",
            model: "claude-sonnet",
            state: "failed",
            failure_kind: "rate_limit",
            started_at: fiveMinutesAgo,
            finished_at: fiveMinutesAgo,
            duration_ms: 450,
            replay_safe: true,
            tokens: { context_used: null, context_window: null, input: 1200, output: 100, cache_read: 500, cache_write: 0 },
          },
          {
            seq: 2,
            reason: "fallback",
            target: "secondary",
            backend: "codex",
            model: null,
            state: "failed",
            failure_kind: "timeout",
            started_at: fiveMinutesAgo,
            finished_at: fiveMinutesAgo,
            duration_ms: 4500,
            replay_safe: false,
            tokens: { context_used: null, context_window: null, input: null, output: null, cache_read: null, cache_write: null },
          },
        ],
      },
    });
  });

  await page.goto("/dashboard/jobs/e2e-failover-001?tab=attempts");

  const rowButton = page.getByRole("button", { name: /^consult · failover-1\s+/ });
  await expect(rowButton).toContainText("failed");
  await expect(rowButton).toContainText("5 minutes ago");
  await expect(rowButton).toContainText("timeout");

  const panel = page.getByRole("tabpanel", { name: "Attempts" });
  const chainItems = panel.getByRole("list", { name: "Failover chain" }).getByRole("listitem");
  await expect(chainItems).toHaveCount(2);
  await expect(chainItems.nth(0)).toContainText("initial: primary");
  await expect(chainItems.nth(1)).toContainText("fallback: secondary");

  const rows = panel.getByRole("table", { name: "Job attempts" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1)).toContainText("rate_limit");
  await expect(rows.nth(1)).toContainText("450 ms");
  await expect(rows.nth(2)).toContainText("timeout");
  await expect(rows.nth(2)).toContainText("4.5 s");
});

test("Overview, Insights, and Targets keep normal document scroll", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 300 });
  for (const [path, heading] of [
    ["/dashboard/", "Overview"],
    ["/dashboard/insights", "Insights"],
    ["/dashboard/targets", "Targets"],
  ] as const) {
    await page.goto(path);
    await expect(page.getByRole("heading", { level: 1, name: heading })).toBeVisible();
    const metrics = await page.evaluate(() => {
      window.scrollTo(0, 200);
      return {
        scrollHeight: document.scrollingElement?.scrollHeight ?? 0,
        innerHeight: window.innerHeight,
        scrollY: window.scrollY,
      };
    });
    expect(metrics.scrollHeight).toBeGreaterThan(metrics.innerHeight);
    expect(metrics.scrollY).toBeGreaterThan(0);
  }
});

test("update banner shows across views without scrolling the console frame and stays closed for the same version after reload", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.route("**/dashboard/api/update", async (route) => {
    await route.fulfill({ json: { update_available: true, latest_version: "9.9.9" } });
  });

  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();

  const updateBanner = page.getByRole("region", { name: "Update available" });
  await expect(updateBanner).toBeVisible();
  await expect(updateBanner).toContainText("Refract 9.9.9 is available. Run: refract update");
  await expect(page.getByRole("banner")).toHaveCount(1);
  await expect(page.getByRole("alert")).toHaveCount(0);

  await page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Jobs" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(updateBanner).toBeVisible();

  const frameMetrics = await page.evaluate(() => {
    const shell = document.querySelector("#root > div") as HTMLElement | null;
    return {
      docScrollHeight: document.scrollingElement?.scrollHeight ?? 0,
      innerHeight: window.innerHeight,
      shellScrollHeight: shell?.scrollHeight ?? 0,
      shellClientHeight: shell?.clientHeight ?? 0,
    };
  });
  expect(frameMetrics.docScrollHeight).toBeLessThanOrEqual(frameMetrics.innerHeight);
  expect(frameMetrics.shellScrollHeight).toBeLessThanOrEqual(frameMetrics.shellClientHeight);

  await updateBanner.getByRole("button", { name: "Close update notice" }).click();
  await expect(updateBanner).toHaveCount(0);

  const reloadUpdate = page.waitForResponse((response) => new URL(response.url()).pathname === "/dashboard/api/update" && response.status() === 200);
  await page.reload();
  const reloadResponse = await reloadUpdate;
  await reloadResponse.finished();
  await expect(page.getByRole("navigation", { name: "Views" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");
  await page.waitForFunction(() =>
    performance.getEntriesByType("resource").some((entry) => {
      const resource = entry as PerformanceResourceTiming;
      return new URL(resource.name).pathname === "/dashboard/api/update" && resource.responseEnd > 0;
    }),
  );
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
      }),
  );
  await expect(updateBanner).toHaveCount(0);
});
