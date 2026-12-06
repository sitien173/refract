import { expect, test } from "@playwright/test";
import { createCard, jobState, submitJob } from "./helpers";

test("cancel reports the request and later the final state", async ({ page, request }) => {
  const jobId = await submitJob(request, "E2E_MODE=block\nE2E blocking job");
  try {
    await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("running");
    await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
    await expect(page.getByRole("heading", { name: `Job ${jobId}` })).toBeVisible();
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
  await expect(page.getByRole("heading", { name: `Job ${sourceId}` })).toBeVisible();
  await page.getByRole("button", { name: "Retry job" }).click();
  await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Retry started");
  await expect(page).not.toHaveURL(new RegExp(`/dashboard/jobs/${encodeURIComponent(sourceId)}$`));
  const retriedId = decodeURIComponent(new URL(page.url()).pathname.split("/").pop() ?? "");
  expect(retriedId).not.toBe(sourceId);
  await expect(page.getByRole("heading", { name: `Job ${retriedId}` })).toBeVisible();
  await expect.poll(() => jobState(request, retriedId), { timeout: 20_000 }).toBe("succeeded");
});

test("answer delivers through the pending question", async ({ page, request }) => {
  const question = "Which actions e2e branch should run?";
  const jobId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
  await page.goto(`/dashboard/jobs/${encodeURIComponent(jobId)}`);
  await page.getByRole("button", { name: "Answer question" }).click();
  await expect(page.getByText(question)).toBeVisible();
  await page.getByLabel("Your answer").fill("branch a");
  await page.getByRole("button", { name: "Send answer" }).click();
  await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Answer sent");
  await expect.poll(() => jobState(request, jobId), { timeout: 20_000 }).toBe("succeeded");
});

test("keyboard-only workflow opens a job and a card, then cancels, retries, and answers", async ({ page, request }) => {
  test.setTimeout(60_000);
  const card = await createCard(request, "Keyboard Palette E2E Card", "Opened from command palette");
  const cancelId = await submitJob(request, "E2E_MODE=block\nE2E keyboard cancel job");
  let askId: string | null = null;

  try {
    await expect.poll(() => jobState(request, cancelId), { timeout: 20_000 }).toBe("running");
    await page.goto("/dashboard/jobs");
    await expect(page.getByRole("region", { name: "Job list" })).toBeVisible();

    // Open command palette with Ctrl+K, verify missing job ID error keeps palette open, then open the running job.
    await page.keyboard.press("Control+k");
    const paletteInput = page.getByRole("combobox", { name: "Command palette" });
    await expect(paletteInput).toBeFocused();
    await page.keyboard.type("missing-keyboard-job");
    await page.keyboard.press("Enter");
    await expect(page.getByRole("dialog", { name: "Command palette" }).getByRole("alert")).toHaveText("No job matches this ID");
    await expect(paletteInput).toBeVisible();

    await page.keyboard.press("Control+a");
    await page.keyboard.press("Backspace");
    await page.keyboard.type(cancelId);
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(new RegExp(`/dashboard/jobs/${encodeURIComponent(cancelId)}$`));
    await expect(page.getByRole("heading", { name: `Job ${cancelId}` })).toBeVisible();
    await expect(page.getByRole("dialog", { name: "Command palette" })).toHaveCount(0);

    // Cancel with c -> confirmation AlertDialog -> confirm via keyboard.
    await page.keyboard.press("c");
    await expect(page.getByRole("alertdialog", { name: "Cancel this job?" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Keep job" })).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(page.getByRole("button", { name: "Confirm cancellation" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Cancellation requested");
    await expect.poll(() => jobState(request, cancelId), { timeout: 20_000 }).toBe("cancelled");
    await expect(page.getByRole("region", { name: "Job detail" }).getByText("cancelled", { exact: true })).toBeVisible({ timeout: 20_000 });

    // Pressing c on a finished job changes nothing and announces why.
    await page.keyboard.press("c");
    await expect(page.getByRole("alertdialog")).toHaveCount(0);
    await expect(page.getByRole("status", { name: "Announcements" })).toContainText(/Cannot cancel/i);

    // Retry a finished job via Ctrl+K and r.
    const retrySourceId = await submitJob(request, "E2E keyboard retry source");
    await expect.poll(() => jobState(request, retrySourceId), { timeout: 20_000 }).toBe("succeeded");
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("combobox", { name: "Command palette" })).toBeFocused();
    await page.keyboard.type(retrySourceId);
    await page.keyboard.press("Enter");
    await expect(page.getByRole("heading", { name: `Job ${retrySourceId}` })).toBeVisible();
    await expect(page.getByRole("region", { name: "Job detail" }).getByText("succeeded", { exact: true })).toBeVisible();

    await page.keyboard.press("r");
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Retry started");
    await expect(page).not.toHaveURL(new RegExp(`/dashboard/jobs/${encodeURIComponent(retrySourceId)}$`));
    const retriedId = decodeURIComponent(new URL(page.url()).pathname.split("/").pop() ?? "");
    expect(retriedId).not.toBe(retrySourceId);
    await expect.poll(() => jobState(request, retriedId), { timeout: 20_000 }).toBe("succeeded");

    // Answer a pending question via Ctrl+K, a, typing shortcut characters safely, and Enter.
    const question = "Which keyboard path should run?";
    askId = await submitJob(request, `E2E_MODE=ask\nE2E_ASK: ${question}`);
    await expect
      .poll(
        async () => {
          const response = await request.get(`/dashboard/api/jobs/${encodeURIComponent(askId ?? "")}`);
          return ((await response.json()) as { pending_question: unknown }).pending_question;
        },
        { timeout: 20_000 },
      )
      .not.toBeNull();
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("combobox", { name: "Command palette" })).toBeFocused();
    await page.keyboard.type(askId);
    await page.keyboard.press("Enter");
    await expect(page.getByRole("heading", { name: `Job ${askId}` })).toBeVisible();
    await expect(page.getByRole("button", { name: "Answer question" })).toBeVisible({ timeout: 20_000 });

    await page.keyboard.press("a");
    await expect(page.getByRole("dialog", { name: "Answer question" })).toBeVisible();
    await expect(page.getByText(question)).toBeVisible();
    await expect(page.getByLabel("Your answer")).toBeFocused();
    await page.keyboard.type("c r a ? 2 keyboard branch");
    await expect(page.getByRole("alertdialog")).toHaveCount(0);
    await page.keyboard.press("Enter");
    await expect(page.getByRole("status", { name: "Announcements" })).toHaveText("Answer sent");
    await expect.poll(() => jobState(request, askId), { timeout: 20_000 }).toBe("succeeded");

    // Open a card by title from the command palette and verify it opens in the card detail pane.
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("combobox", { name: "Command palette" })).toBeFocused();
    await page.keyboard.type("Keyboard Palette E2E Card");
    await expect(page.getByRole("group", { name: "Cards" }).getByRole("option", { name: /^Keyboard Palette E2E Card/ })).toBeVisible();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(new RegExp(`/dashboard/board\\?.*card=${encodeURIComponent(card.id)}`));
    const cardPane = page.getByRole("region", { name: "Card detail" });
    await expect(cardPane).toBeVisible();
    await expect(cardPane.getByRole("heading", { level: 2, name: "Keyboard Palette E2E Card" })).toBeVisible();
    await expect(page.getByRole("dialog", { name: "Card detail" })).toHaveCount(0);
  } finally {
    await request.post(`/dashboard/api/jobs/${encodeURIComponent(cancelId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
    if (askId) {
      await request.post(`/dashboard/api/jobs/${encodeURIComponent(askId)}/cancel`, { headers: { "X-Refract-Dashboard": "1" }, data: {} }).catch(() => undefined);
    }
  }
});
