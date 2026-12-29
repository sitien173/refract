import { expect, test } from "@playwright/test";
import { cancelActiveJob, jobState, submitJob } from "./helpers";

test("overview loads seeded data without fetching jobs, shows only the two panes, opens the filtered console, and redirects legacy URLs", async ({ page }) => {
  const jobListRequests: string[] = [];
  const removedPaneRequests: string[] = [];
  page.on("request", (request) => {
    const pathname = new URL(request.url()).pathname;
    if (pathname === "/dashboard/api/jobs") {
      jobListRequests.push(request.url());
    }
    if (pathname === "/dashboard/api/stats" || pathname === "/dashboard/api/targets") {
      removedPaneRequests.push(request.url());
    }
  });

  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav.getByRole("link")).toHaveText(["Overview", "Jobs", "Boards", "Memory"]);
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");

  const main = page.getByRole("main");
  await expect(main.getByRole("heading", { level: 2 })).toHaveText(["Waiting for you", "Recent failures", "Now running", "Open boards"]);
  await expect(page.getByRole("region", { name: "Now running" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Waiting for you" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Recent failures" })).toBeVisible();
  const boards = page.getByRole("region", { name: "Open boards", exact: true });
  await expect(boards.getByRole("link", { name: "e2e-board", exact: true })).toHaveAttribute("href", /\/dashboard\/boards\/[^/]+$/);
  await expect(boards.getByRole("link", { name: "Open board e2e-board" })).toHaveAttribute("href", /\/dashboard\/boards\/[^/]+$/);
  const summary = page.getByRole("region", { name: "Summary", exact: true });
  await expect(summary).toContainText("Running plans");
  await expect(summary).toContainText("Active boards");

  for (const name of ["Status summary", "Status", "Quotas", "Jobs", "Tokens", "Failover", "Sessions", "Targets", "Coordinator progress"]) {
    await expect(page.getByRole("region", { name, exact: true })).toHaveCount(0);
  }
  await expect(page.getByRole("group", { name: "Time range" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Refresh quotas" })).toHaveCount(0);

  expect(jobListRequests).toEqual([]);
  expect(removedPaneRequests).toEqual([]);

  await page.getByRole("region", { name: "Now running" }).getByRole("link", { name: "View console" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs\?state=running$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(nav.getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
  expect(jobListRequests.length).toBeGreaterThan(0);

  await page.goto("/dashboard/?state=failed");
  await expect(page).toHaveURL(/\/dashboard\/jobs\?state=failed$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Filter by state" })).toContainText("failed");

  for (const path of ["/dashboard/unknown-view"]) {
    await page.goto(path);
    await expect(page).toHaveURL(/\/dashboard\/$/);
    await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  }
});

test("overview surfaces a live pending question under Waiting for you and links directly to the job", async ({ page, request }) => {
  const question = "Should the overview test proceed?";
  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Live");
  await expect(page.getByRole("region", { name: "Now running" })).toBeVisible();

  const jobId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  try {
    const needsAttention = page.getByRole("region", { name: "Waiting for you" });
    const questionItem = needsAttention.getByRole("listitem").filter({ hasText: question });
    await expect(questionItem).toBeVisible({ timeout: 20_000 });
    await expect(questionItem).toContainText("Pending question");
    const questionLink = questionItem.getByRole("link", { name: `Details for job ${jobId}` });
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
    await cancelActiveJob(request, jobId);
  }
});

test("Overview skips the job list query, the navigation has 3 links, and back and forward follow the views", async ({ page }) => {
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
  await expect(nav.getByRole("link")).toHaveText(["Overview", "Jobs", "Boards", "Memory"]);
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  await expect(nav.getByRole("link", { name: "Jobs" })).not.toHaveAttribute("aria-current", "page");
  expect(jobListRequests).toEqual([]);

  await nav.getByRole("link", { name: "Jobs" }).click();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(nav.getByRole("link", { name: "Jobs" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Jobs" }).getByText("Seeded dashboard job 100", { exact: true })).toBeVisible();
  expect(jobListRequests.length).toBeGreaterThan(0);

  await page.goBack();
  await expect(page).toHaveURL(/\/dashboard\/$/);
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();

  await page.goForward();
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByRole("region", { name: "Job console" })).toBeVisible();
});

test("a direct load of /dashboard/boards opens the Boards page", async ({ page }) => {
  await page.goto("/dashboard/boards");
  await expect(page).toHaveURL(/\/dashboard\/boards$/);
  await expect(page.getByRole("heading", { level: 1, name: "Boards" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Boards" })).toHaveAttribute("aria-current", "page");
});

test("the shell is a 224 px left sidebar at 1440 px and a top bar at 900 px", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/dashboard/");
  const header = page.getByRole("banner");
  const openBoards = page.getByRole("navigation", { name: "Open boards" });
  await expect(openBoards.getByRole("link", { name: /^e2e-board/ })).toBeVisible();
  expect(await header.boundingBox()).toEqual({ x: 0, y: 0, width: 224, height: 900 });
  expect((await page.getByRole("main").boundingBox())?.x).toBeGreaterThanOrEqual(224);
  // The sidebar never scrolls sideways, so the quota rows and the palette button fit inside it. The fonts differ in
  // width between systems, so the second pass widens the text.
  const outside = () =>
    header.evaluate((el) =>
      [...el.querySelectorAll("*")]
        .filter((node) => node.getBoundingClientRect().right > (node.closest("button")?.getBoundingClientRect().right ?? 224))
        .map((node) => node.textContent),
    );
  expect(await outside()).toEqual([]);
  await page.addStyleTag({ content: "* { letter-spacing: 0.06em; }" });
  expect(await outside()).toEqual([]);

  await page.setViewportSize({ width: 900, height: 900 });
  await expect(openBoards).toBeHidden();
  const bar = await header.boundingBox();
  expect(bar?.width).toBe(900);
  expect((await page.getByRole("main").boundingBox())?.y).toBeGreaterThanOrEqual(bar?.height ?? 900);
});

test("Overview keeps its counts line at 32 px and fits a 390 px screen", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/dashboard/");
  const counts = page.getByRole("region", { name: "Summary", exact: true });
  await expect(counts).toContainText("Active boards");
  expect((await counts.boundingBox())?.height).toBe(32);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});

test("the old Insights, Targets, and Usage paths open Overview at /dashboard/", async ({ page }) => {
  for (const path of ["/dashboard/insights?days=30", "/dashboard/targets", "/dashboard/usage"]) {
    await page.goto(path);
    await expect(page).toHaveURL(/\/dashboard\/$/);
    await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
    await expect(page.getByRole("navigation", { name: "Views" }).getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("region", { name: "Open boards", exact: true })).toBeVisible();
  }
});

test("shows Reconnecting when the server event stream fails", async ({ page }) => {
  await page.route("**/dashboard/api/events", async (route) => {
    await route.fulfill({ status: 503, body: "unavailable" });
  });

  await page.goto("/dashboard/jobs");
  await expect(page.getByRole("status", { name: "Live updates" })).toHaveText("Reconnecting");
});

test("opens the Attempts tab of a seeded job by click and by ?tab=attempts deep link", async ({ page }) => {
  await page.goto("/dashboard/jobs/e2e-seed-100");
  await expect(page.getByRole("region", { name: "Job detail" }).getByText("Job e2e-seed-100", { exact: true })).toBeVisible();

  const seededRow = page.getByRole("button", { name: /^Seeded dashboard job 100\s+/ });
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
  await expect(firstRowCells.nth(5)).toHaveText("default");
  await expect(firstRowCells.nth(6)).toHaveText("succeeded");
  await expect(firstRowCells.nth(9)).toHaveText("1.0 s");
  await expect(firstRowCells.nth(10)).toHaveText("100");
  await expect(firstRowCells.nth(11)).toHaveText("50");
  await expect(firstRowCells.nth(12)).toHaveText("20");
  await expect(firstRowCells.nth(13)).toHaveText("10");
  await expect(firstRowCells.nth(14)).toHaveText("No");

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
    // The server sends the first prompt line as the title.
    title: "Test failover prompt",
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

  const rowButton = page.getByRole("button", { name: /^Test failover prompt\s+/ });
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

test("Overview keeps normal document scroll", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 300 });
  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();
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

test("overview nests running jobs under Coordinator steps inside Now running", async ({ page }) => {
  await page.route("**/dashboard/api/overview", async (route) => {
    const response = await route.fetch();
    const overview = (await response.json()) as Record<string, unknown>;
    await route.fulfill({
      response,
      json: {
        ...overview,
        active: [
          {
            id: "job-demo-1",
            state: "running",
            agent: "worker-implement",
            profile: "base",
            target: "e2e",
            project_root: "/work/refract-demo/",
            created_at: "2026-12-10T09:00:00Z",
            started_at: "2026-12-10T09:01:00Z",
            attempt_seq: 1,
            attempt_started_at: "2026-12-10T09:01:00Z",
            timeout_s: 0,
            deadline_at: null,
            steps: null,
            pending_question: null,
          },
        ],
        coordinator_progress: [
          {
            repo_root: "/work/refract-demo",
            title: "Phase 4 rollout",
            steps: [
              { title: "Schemas", status: "done" },
              { title: "UI cards", status: "in_progress" },
            ],
            first_seen_at: "2026-12-10T09:00:00Z",
            updated_at: "2026-12-10T09:05:00Z",
            finished_at: "2026-12-10T09:07:30Z",
            branch: "feat/demo",
          },
        ],
      },
    });
  });

  await page.goto("/dashboard/");
  await expect(page.getByRole("heading", { level: 1, name: "Overview" })).toBeVisible();

  await expect(page.getByRole("region", { name: "Coordinator progress" })).toHaveCount(0);
  const nowRunning = page.getByRole("region", { name: "Now running" });
  const card = nowRunning.getByRole("article", { name: "Phase 4 rollout" });
  await expect(card).toBeVisible();
  await expect(card).toContainText("1 of 2 steps done");
  await expect(card.getByTitle("/work/refract-demo")).toHaveText("/work/refract-demo");
  await expect(card.getByText("refract-demo")).toBeVisible();
  await expect(card.getByTestId("coordinator-branch")).toHaveText("feat/demo");
  await expect(card.getByTestId("coordinator-elapsed")).toHaveText("7m 30s");
  await expect(card).toContainText("Current step: UI cards");
  await expect(card.getByRole("listitem").first()).toContainText("Step 1 done");
  await expect(card.getByRole("listitem").nth(1)).toContainText("UI cards");
  await expect(card.getByRole("listitem").nth(1).getByRole("table", { name: "UI cards jobs" }).getByRole("link", { name: "job-demo-1" })).toBeVisible();
  await card.getByText("Step 1 done").click();
  await expect(card.getByRole("listitem").filter({ hasText: "Schemas" }).last()).toBeVisible();
  await expect(nowRunning.getByRole("table", { name: "Now running jobs" })).toHaveCount(0);
});

test("a waiting session question shows in the nav and the tab title on the Jobs page", async ({ page }) => {
  await page.route("**/dashboard/api/session-questions", async (route) => {
    const now = Date.now();
    await route.fulfill({
      json: {
        items: [
          {
            id: "e2e-ask",
            kind: "reply",
            session_id: "s1",
            cwd: "/work/refract-demo",
            questions: [],
            message: "Ship it?",
            created_at: new Date(now).toISOString(),
            deadline_at: new Date(now + 600_000).toISOString(),
          },
        ],
      },
    });
  });

  await page.goto("/dashboard/jobs");

  const nav = page.getByRole("navigation", { name: "Views" });
  await expect(nav).toContainText("1 waiting");
  await expect(page).toHaveTitle("(1) Refract");
  await expect(nav.getByRole("link")).toHaveText(["Overview", "Jobs", "Boards", "Memory"]);
});
