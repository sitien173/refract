import { afterEach, describe, expect, it, vi } from "vitest";
import { getJobs, getLive, getOverview, getQuotas, getStats, getTargets } from "../api";
import { createMiniAppApi, createTelegramFetcher, TELEGRAM_INIT_DATA_HEADER } from "./fetcher";

function okJson(body: unknown): Response {
  return { ok: true, status: 200, json: vi.fn().mockResolvedValue(body) } as unknown as Response;
}

describe("Telegram fetcher", () => {
  afterEach(() => {
    delete window.Telegram;
  });

  it("adds raw X-Telegram-Init-Data header from window.Telegram.WebApp.initData", async () => {
    const rawInitData = "query_id=AAHdF6IQAAAAAN0XohDhrOrc&user=%7B%22id%22%3A123%7D&auth_date=1700000000&hash=abc123";
    window.Telegram = {
      WebApp: {
        initData: rawInitData,
        ready: vi.fn(),
        expand: vi.fn(),
      },
    };
    const baseFetch = vi.fn().mockResolvedValue(
      okJson({
        now: "2026-12-08T10:00:00Z",
        counts: { running: 0, queued: 0 },
        active: [],
        recent_failures: { since: "2026-12-07T10:00:00Z", count: 0, jobs: [] },
      }),
    );

    const fetcher = createTelegramFetcher(undefined, baseFetch as typeof fetch);
    await getOverview({ fetcher });

    expect(baseFetch).toHaveBeenCalledTimes(1);
    const [url, init] = baseFetch.mock.calls[0];
    expect(url).toBe("/dashboard/api/overview");
    expect(init?.cache).toBe("no-store");
    expect(init?.headers).toBeInstanceOf(Headers);
    expect(new Headers(init?.headers).get(TELEGRAM_INIT_DATA_HEADER)).toBe(rawInitData);
  });

  it("merges existing headers across plain object, Headers, and tuple formats", async () => {
    const baseFetch = vi.fn().mockResolvedValue(okJson({}));
    const fetcher = createTelegramFetcher(() => "auth_date=1700000000&hash=xyz", baseFetch as typeof fetch);

    await fetcher("/dashboard/api/live", { headers: { Accept: "application/json", "X-Custom": "one" } });
    const firstHeaders = baseFetch.mock.calls[0][1]?.headers as Headers;
    expect(firstHeaders.get("Accept")).toBe("application/json");
    expect(firstHeaders.get("X-Custom")).toBe("one");
    expect(firstHeaders.get(TELEGRAM_INIT_DATA_HEADER)).toBe("auth_date=1700000000&hash=xyz");

    await fetcher("/dashboard/api/live", { headers: new Headers({ "X-From-Headers": "two", [TELEGRAM_INIT_DATA_HEADER]: "stale" }) });
    const secondHeaders = baseFetch.mock.calls[1][1]?.headers as Headers;
    expect(secondHeaders.get("X-From-Headers")).toBe("two");
    expect(secondHeaders.get(TELEGRAM_INIT_DATA_HEADER)).toBe("auth_date=1700000000&hash=xyz");

    await fetcher("/dashboard/api/live", { headers: [["X-Tuple", "three"]] });
    const thirdHeaders = baseFetch.mock.calls[2][1]?.headers as Headers;
    expect(thirdHeaders.get("X-Tuple")).toBe("three");
    expect(thirdHeaders.get(TELEGRAM_INIT_DATA_HEADER)).toBe("auth_date=1700000000&hash=xyz");
  });

  it("passes requests through existing api.ts functions with AbortSignal and never sends refresh=1 on quotas", async () => {
    const controller = new AbortController();
    const baseFetch = vi.fn().mockImplementation((url: string) => {
      if (url.startsWith("/dashboard/api/live")) {
        return Promise.resolve(okJson({ generated_at: "2026-12-08T10:00:00Z", counts: { running: 0, queued: 0 }, jobs: [] }));
      }
      if (url.startsWith("/dashboard/api/jobs")) {
        return Promise.resolve(okJson({ jobs: [], next_cursor: null, options: { states: [], projects: [], agents: [], targets: [] } }));
      }
      if (url.startsWith("/dashboard/api/stats")) {
        return Promise.resolve(
          okJson({
            days: 7,
            work_delegated: { by_agent: {}, by_state: {}, breakdown: [], worker_hours: 0, success_rate: 0, daily: {} },
            failover_saves: { skipped_targets: 0, retries: 0, attempts_by_reason: {}, unknown_skipped_targets: 0, unknown_attempts: 0 },
            tokens: {
              total: { input: 0, uncached_input: 0, output: 0, cache_read: 0, cache_write: 0, jobs: 0, cache_hit_ratio: 0 },
              by_backend: {},
              by_model: {},
              by_target: {},
            },
          }),
        );
      }
      if (url.startsWith("/dashboard/api/quotas")) {
        return Promise.resolve(okJson({ probing: false, providers: [] }));
      }
      return Promise.resolve(
        okJson({
          targets: [],
          config: {
            attempted_at: "",
            successful_at: "",
            source_path: "/etc/refract.toml",
            modification_time: "",
            revision: "r1",
            valid: true,
            latest_error: "",
            last_known_good_revision: "r1",
          },
        }),
      );
    });

    const fetcher = createTelegramFetcher(() => "auth_date=1700000000&hash=sig", baseFetch as typeof fetch);
    const api = createMiniAppApi(fetcher);

    await getLive({ fetcher, signal: controller.signal });
    await getJobs({ state: "running" }, { fetcher, signal: controller.signal });
    await getStats(7, 0, { fetcher, signal: controller.signal });
    await getQuotas({ fetcher, signal: controller.signal });
    await getTargets({ fetcher, signal: controller.signal });
    await api.getQuotas(controller.signal);

    expect(baseFetch).toHaveBeenCalledTimes(6);
    for (const [url, init] of baseFetch.mock.calls) {
      expect(new Headers(init?.headers).get(TELEGRAM_INIT_DATA_HEADER)).toBe("auth_date=1700000000&hash=sig");
      expect(init?.signal).toBe(controller.signal);
      expect(String(url)).not.toContain("refresh=1");
    }
  });
});
