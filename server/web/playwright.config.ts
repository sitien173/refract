import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, devices } from "@playwright/test";

const port = process.env.E2E_PORT ?? "18765";
const serverDirectory = fileURLToPath(new URL("../", import.meta.url));
const baseURL = `http://127.0.0.1:${port}`;
// REFRACT_BIN selects the server under test. The seeded server starts in another directory, so a relative path
// resolves here, against the directory that the run starts in. Without REFRACT_BIN the debug build of this checkout runs.
const serverEnvironment: Record<string, string> = process.env.REFRACT_BIN ? { REFRACT_BIN: resolve(process.env.REFRACT_BIN) } : {};

export default defineConfig({
  testDir: "./e2e",
  timeout: 30_000,
  // All specs share one seeded daemon with max_jobs=2 and single-concurrency targets; serialize to prevent slot and SSE contention.
  workers: 1,
  reporter: [["html", { outputFolder: "playwright-report", open: "never" }]],
  use: {
    ...devices["Desktop Chrome"],
    baseURL,
    headless: true,
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    command: "uv run python -m tests.e2e.serve_seeded",
    cwd: serverDirectory,
    env: serverEnvironment,
    url: `${baseURL}/dashboard/api/targets`,
    reuseExistingServer: !process.env.CI,
    gracefulShutdown: { signal: "SIGTERM", timeout: 15_000 },
    timeout: 120_000,
  },
});
