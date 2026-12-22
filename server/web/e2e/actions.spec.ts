import { expect, test } from "@playwright/test";
import { jobState, openedJob, submitJob } from "./helpers";

test("cancel reports the request and later the final state", async ({ page, request }) => {
  const jobId = await submitJob(request, "E2E_MODE=block\nE2E blocking job");
  try {
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("running");
    await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
    await expect(openedJob(page, jobId)).toBeVisible();
    await page.getByRole("button", { name: "Cancel job" }).click();
    await page.getByRole("button", { name: "Confirm cancellation" }).click();
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Cancellation requested");
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("cancelled");
    await expect(page.getByRole("region", { name: "Job detail" }).getByText("cancelled", { exact: true })).toBeVisible({ timeout: 20_000 });
  } finally {
    await request.post(`/dashboard/api/jobs/${encodeURIComponent(jobId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
  }
});

test("retry opens the new job", async ({ page, request }) => {
  // Retry a job of its own so the seeded profile keeps exactly the seeded jobs for the other tests.
  const sourceId = await submitJob(request, "E2E retry source job");
  await expect.poll(() => jobState(request, sourceId), { timeout: 20_000 }).toBe("succeeded");
  await page.goto(`/dashboard/jobs/${encodeURIComponent(sourceId)}`);
  await expect(openedJob(page, sourceId)).toBeVisible();
  // The first prompt line is the job title.
  await expect(page.getByRole("heading", { level: 2, name: "E2E retry source job" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Cancel job" })).toHaveCount(0);
  // A succeeded job offers "Run again"; "Retry" is for failed, cancelled, or interrupted jobs.
  await page.getByRole("button", { name: "Run again" }).click();
  await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Retry started");
  await expect(page).not.toHaveURL(new RegExp(`/dashboard/jobs/${encodeURIComponent(sourceId)}$`));
  const retriedId = decodeURIComponent(new URL(page.url()).pathname.split("/").pop() ?? "");
  expect(retriedId).not.toBe(sourceId);
  await expect(openedJob(page, retriedId)).toBeVisible();
  await expect.poll(() => jobState(request, retriedId), { timeout: 20_000 }).toBe("succeeded");
});

test("answer delivers through the pending question", async ({ page, request }) => {
  const question = "Which actions e2e branch should run?";
  const jobId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  try {
    await expect
      .poll(
        async () => {
          const response = await request.get(`/dashboard/api/jobs/${encodeURIComponent(jobId)}`);
          return ((await response.json()) as { pending_question: { text: string } | null }).pending_question?.text ?? null;
        },
        { timeout: 20_000 },
      )
      .toBe(question);
    await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
    await page.getByRole("button", { name: "Answer question" }).click();
    await expect(page.getByText(question)).toBeVisible();
    await page.getByLabel("Your answer").fill("branch a");
    await page.getByRole("button", { name: "Send answer" }).click();
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Answer sent");
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("succeeded");
  } finally {
    const state = await jobState(request, jobId).catch(() => "succeeded");
    if (state === "running" || state === "queued") {
      await request.post(`/dashboard/api/jobs/${encodeURIComponent(jobId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
    }
  }
});

test("dismiss hides a failed job, Show dismissed shows it with Undismiss, and a direct URL opens it", async ({ page }) => {
  // Route a failed job so the shared seeded daemon keeps zero recent failures for Overview E2E specs.
  let dismissed = false;
  const failedSummary = {
    id: "e2e-dismiss-failed",
    state: "failed",
    project_id: "e2e-project",
    project_root: "/tmp/e2e-project",
    repo_root: "/tmp/e2e-project",
    branch: "main",
    removed: false,
    dismissed: false,
    agent: "consult",
    profile: "e2e",
    target: "e2e",
    effective_reasoning: "",
    session: "failed-row-s",
    from_job: "",
    failure_kind: "context_overflow",
    created_at: "2026-12-08T10:05:00Z",
    updated_at: "2026-12-08T10:05:05Z",
  };
  await page.route(/\/dashboard\/api\/jobs(\?.*)?$/, async (route) => {
    if (route.request().method() !== "GET") {
      await route.continue();
      return;
    }
    const showDismissed = new URL(route.request().url()).searchParams.get("show_dismissed") === "1";
    await route.fulfill({
      json: {
        jobs: !dismissed || showDismissed ? [{ ...failedSummary, dismissed }] : [],
        next_cursor: null,
        options: {
          states: ["failed"],
          projects: [{ id: "e2e-project", root: "/tmp/e2e-project" }],
          repos: [{ root: "/tmp/e2e-project", worktrees: [{ project_id: "e2e-project", root: "/tmp/e2e-project", branch: "main", removed: false }] }],
          agents: ["consult"],
          targets: ["e2e"],
        },
      },
    });
  });
  await page.route(/\/dashboard\/api\/jobs\/e2e-dismiss-failed(\?.*)?$/, async (route) => {
    await route.fulfill({
      json: {
        ...failedSummary,
        dismissed,
        started_at: "2026-12-08T10:05:00Z",
        finished_at: "2026-12-08T10:05:05Z",
        prompt: "Failed job prompt",
        result: { text: null, error: "context_length_exceeded", failure_kind: "context_overflow", model: "e2e", duration_ms: 5000, tokens: {} },
        pending_question: null,
      },
    });
  });
  await page.route("**/dashboard/api/jobs/e2e-dismiss-failed/dismiss", async (route) => {
    const body = route.request().postDataJSON() as { dismissed: boolean };
    dismissed = body.dismissed;
    await route.fulfill({ json: { job_id: "e2e-dismiss-failed", dismissed } });
  });

  const listNav = page.getByRole("navigation", { name: "Jobs" });
  const jobRow = listNav.getByRole("button", { name: /failed-row-s/ });

  await page.goto("/dashboard/jobs/e2e-dismiss-failed");
  await expect(openedJob(page, "e2e-dismiss-failed")).toBeVisible();
  await expect(jobRow).toBeVisible();

  await page.getByRole("button", { name: "Dismiss", exact: true }).click();
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
  await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Job dismissed");
  await expect(page).toHaveURL(/\/dashboard\/jobs$/);
  await expect(page.getByText("Select a job to view its details.")).toBeVisible();
  await expect(jobRow).toHaveCount(0);

  await page.getByRole("switch", { name: "Show dismissed" }).click();
  await expect(page).toHaveURL(/[?&]show_dismissed=1/);
  await expect(jobRow).toBeVisible();

  await jobRow.click();
  await expect(openedJob(page, "e2e-dismiss-failed")).toBeVisible();
  await expect(page.getByRole("button", { name: "Undismiss", exact: true })).toBeVisible();

  await page.goto("/dashboard/jobs/e2e-dismiss-failed");
  await expect(openedJob(page, "e2e-dismiss-failed")).toBeVisible();
  await expect(page.getByRole("button", { name: "Undismiss", exact: true })).toBeVisible();
  await expect(jobRow).toHaveCount(0);

  await page.getByRole("button", { name: "Undismiss", exact: true }).click();
  await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Job restored");
  await expect(page.getByRole("button", { name: "Dismiss", exact: true })).toBeVisible();
  await expect(jobRow).toBeVisible();
});

test("dismiss and undismiss persist against the server for a cancelled job", async ({ page, request }) => {
  const jobId = await submitJob(request, "E2E_MODE=block\nE2E dismissable cancelled job");
  try {
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("running");
    const detailResp = await request.get(`/dashboard/api/jobs/${encodeURIComponent(jobId)}`);
    const { session } = (await detailResp.json()) as { session: string };
    const listNav = page.getByRole("navigation", { name: "Jobs" });
    const jobRow = listNav.getByRole("button", { name: new RegExp(session) });

    await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
    await expect(openedJob(page, jobId)).toBeVisible();
    await page.getByRole("button", { name: "Cancel job" }).click();
    await page.getByRole("button", { name: "Confirm cancellation" }).click();
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("cancelled");
    await expect(page.getByRole("button", { name: "Dismiss", exact: true })).toBeVisible({ timeout: 20_000 });
    await expect(jobRow).toBeVisible();

    await page.getByRole("button", { name: "Dismiss", exact: true }).click();
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Job dismissed");
    await expect(page).toHaveURL(/\/dashboard\/jobs$/);
    await expect(jobRow).toHaveCount(0);

    await page.getByRole("switch", { name: "Show dismissed" }).click();
    await expect(jobRow).toBeVisible();
    await jobRow.click();
    await expect(page.getByRole("button", { name: "Undismiss", exact: true })).toBeVisible();

    await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
    await expect(page.getByRole("button", { name: "Undismiss", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Undismiss", exact: true }).click();
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Job restored");
    await expect(jobRow).toBeVisible();
  } finally {
    await request.post(`/dashboard/api/jobs/${encodeURIComponent(jobId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
  }
});
