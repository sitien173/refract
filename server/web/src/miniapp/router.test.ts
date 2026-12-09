import { describe, expect, it } from "vitest";
import { miniAppJobPath, miniAppJobsPath, miniAppOverviewPath, miniAppTargetsPath, miniAppUsagePath, readMiniAppRoute } from "./router";

describe("mini app router", () => {
  it("resolves overview, jobs list, job detail, usage, and targets paths", () => {
    expect(readMiniAppRoute(new URL("https://example.com/miniapp"))).toEqual({ screen: "overview", jobId: null, state: "", days: 7 });
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/"))).toEqual({ screen: "overview", jobId: null, state: "", days: 7 });
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/jobs?state=failed"))).toEqual({ screen: "jobs", jobId: null, state: "failed", days: 7 });
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/jobs/job-42"))).toEqual({ screen: "jobs", jobId: "job-42", state: "", days: 7 });
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/usage?days=30"))).toEqual({ screen: "usage", jobId: null, state: "", days: 30 });
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/targets"))).toEqual({ screen: "targets", jobId: null, state: "", days: 7 });
  });

  it("ignores Telegram launch hash data and decodes encoded job IDs", () => {
    const deepLink = new URL("https://example.com/miniapp/jobs/job%2F1#tgWebAppData=abc&tgWebAppVersion=7.0");
    expect(readMiniAppRoute(deepLink)).toEqual({ screen: "jobs", jobId: "job/1", state: "", days: 7 });
  });

  it("falls back to overview for unknown paths and 7 days for invalid stats window", () => {
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/unknown"))).toEqual({ screen: "overview", jobId: null, state: "", days: 7 });
    expect(readMiniAppRoute(new URL("https://example.com/miniapp/usage?days=99"))).toEqual({ screen: "usage", jobId: null, state: "", days: 7 });
  });

  it("builds canonical mini app paths", () => {
    expect(miniAppOverviewPath()).toBe("/miniapp/");
    expect(miniAppJobsPath()).toBe("/miniapp/jobs");
    expect(miniAppJobsPath("failed")).toBe("/miniapp/jobs?state=failed");
    expect(miniAppJobPath("a/b")).toBe("/miniapp/jobs/a%2Fb");
    expect(miniAppUsagePath(365)).toBe("/miniapp/usage?days=365");
    expect(miniAppTargetsPath()).toBe("/miniapp/targets");
  });
});
