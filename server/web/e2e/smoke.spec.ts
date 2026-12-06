import { expect, test } from "@playwright/test";
import { jobState, submitJob } from "./helpers";

test("daemon serves seeded jobs, deep links, and pending questions", async ({ page, request }, testInfo) => {
  await page.goto("/dashboard/jobs");
  await expect(page.getByText("consult · e2e-seed-100")).toBeVisible();

  const expectedScheme = testInfo.project.use.colorScheme === "dark" ? "dark" : "light";
  const expectedBackground = expectedScheme === "dark" ? "rgb(17, 17, 19)" : "rgb(245, 245, 247)";
  await expect
    .poll(() =>
      page.evaluate(() => ({
        colorScheme: getComputedStyle(document.documentElement).colorScheme,
        backgroundColor: getComputedStyle(document.body).backgroundColor,
      })),
    )
    .toEqual({ colorScheme: expectedScheme, backgroundColor: expectedBackground });

  await page.goto("/dashboard/jobs/e2e-seed-100");
  await expect(page.getByRole("heading", { name: "Job e2e-seed-100" })).toBeVisible();

  const question = "Should we proceed with the e2e check?";
  const jobId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  try {
    await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
    await expect(page.getByRole("heading", { name: `Job ${jobId}` })).toBeVisible();
    await page.getByRole("button", { name: "Answer question" }).click();
    await expect(page.getByText(question)).toBeVisible();
    await page.getByLabel("Your answer").fill("e2e answer");
    await page.getByRole("button", { name: "Send answer" }).click();
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("succeeded");
  } finally {
    await request.post(`/dashboard/api/jobs/${encodeURIComponent(jobId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
  }
});
