import { act, fireEvent, render, renderHook, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { UpdateStatus } from "../api";
import { UPDATE_POLL_MS, useUpdate } from "../hooks/queries";
import { createQueryWrapper, createTestQueryClient } from "../test/query";
import { DISMISSED_VERSION_KEY, UpdateBanner } from "./UpdateBanner";

describe("useUpdate", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("fetches update status under key ['update'] and refetches every 300 s without calling fetch", async () => {
    expect(UPDATE_POLL_MS).toBe(300_000);
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const queryClient = createTestQueryClient();
    const update: UpdateStatus = { update_available: true, latest_version: "4.2.0" };
    const load = vi.fn().mockResolvedValue(update);

    const { result } = renderHook(() => useUpdate({ load }), {
      wrapper: createQueryWrapper(queryClient),
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith(expect.any(AbortSignal));
    expect(result.current.data).toEqual(update);
    expect(queryClient.getQueryData(["update"])).toEqual(update);
    expect(fetchSpy).not.toHaveBeenCalled();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(299_999);
    });
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(load).toHaveBeenCalledTimes(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300_000);
    });
    expect(load).toHaveBeenCalledTimes(3);
    expect(fetchSpy).not.toHaveBeenCalled();
  });
});

describe("UpdateBanner", () => {
  it("renders the update text inside a shrink-0 section with a close button and no banner or alert landmark", () => {
    render(<UpdateBanner update={{ update_available: true, latest_version: "4.2.0" }} />);

    const region = screen.getByRole("region", { name: "Update available" });
    expect(region.tagName).toBe("SECTION");
    expect(region).toHaveClass("shrink-0");
    expect(within(region).getByText("Refract 4.2.0 is available. Run: refract update")).toBeInTheDocument();
    expect(within(region).getByRole("button", { name: "Close update notice" })).toBeInTheDocument();
    expect(screen.queryByRole("banner")).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("renders nothing when no update is available or the version is null or invalid", () => {
    const cases: Array<UpdateStatus | null> = [
      null,
      { update_available: false, latest_version: null },
      { update_available: false, latest_version: "4.2.0" },
      { update_available: true, latest_version: null },
      { update_available: true, latest_version: "v4.2.0" },
    ];
    for (const update of cases) {
      const { container, unmount } = render(<UpdateBanner update={update} />);
      expect(container).toBeEmptyDOMElement();
      unmount();
    }
  });

  it("stores the closed version in localStorage and stays hidden across remounts for equal or older versions", () => {
    const first = render(<UpdateBanner update={{ update_available: true, latest_version: "4.9.0" }} />);
    fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
    expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();
    expect(window.localStorage.getItem(DISMISSED_VERSION_KEY)).toBe("4.9.0");
    first.unmount();

    const sameVersion = render(<UpdateBanner update={{ update_available: true, latest_version: "4.9.0" }} />);
    expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();
    sameVersion.unmount();

    render(<UpdateBanner update={{ update_available: true, latest_version: "4.8.5" }} />);
    expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();
  });

  it("starts with clean localStorage between tests and shows again for a numerically newer version", () => {
    expect(window.localStorage.getItem(DISMISSED_VERSION_KEY)).toBeNull();

    window.localStorage.setItem(DISMISSED_VERSION_KEY, "4.9.0");
    const { rerender } = render(<UpdateBanner update={{ update_available: true, latest_version: "4.10.0" }} />);
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.10.0 is available. Run: refract update");

    fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
    expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();
    expect(window.localStorage.getItem(DISMISSED_VERSION_KEY)).toBe("4.10.0");

    rerender(<UpdateBanner update={{ update_available: true, latest_version: "4.10.1" }} />);
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.10.1 is available. Run: refract update");

    rerender(<UpdateBanner update={{ update_available: true, latest_version: "5.0.0" }} />);
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 5.0.0 is available. Run: refract update");
  });

  it("ignores a corrupt dismissed value stored in localStorage", () => {
    window.localStorage.setItem(DISMISSED_VERSION_KEY, "not-a-version");
    render(<UpdateBanner update={{ update_available: true, latest_version: "4.2.0" }} />);
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.2.0 is available. Run: refract update");
  });

  it("keeps a newer dismissed version written by another tab when dismissing an older version", () => {
    const { rerender } = render(<UpdateBanner update={{ update_available: true, latest_version: "4.9.0" }} />);
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.9.0 is available. Run: refract update");

    window.localStorage.setItem(DISMISSED_VERSION_KEY, "4.10.0");

    fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
    expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();
    expect(window.localStorage.getItem(DISMISSED_VERSION_KEY)).toBe("4.10.0");

    rerender(<UpdateBanner update={{ update_available: true, latest_version: "4.10.0" }} />);
    expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();

    rerender(<UpdateBanner update={{ update_available: true, latest_version: "4.10.1" }} />);
    expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.10.1 is available. Run: refract update");
  });

  it("replaces an older or corrupt version written after mount with the dismissed version", () => {
    const older = render(<UpdateBanner update={{ update_available: true, latest_version: "4.10.0" }} />);
    window.localStorage.setItem(DISMISSED_VERSION_KEY, "4.9.0");
    fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
    expect(window.localStorage.getItem(DISMISSED_VERSION_KEY)).toBe("4.10.0");
    older.unmount();

    window.localStorage.removeItem(DISMISSED_VERSION_KEY);
    render(<UpdateBanner update={{ update_available: true, latest_version: "4.10.0" }} />);
    window.localStorage.setItem(DISMISSED_VERSION_KEY, "corrupt");
    fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
    expect(window.localStorage.getItem(DISMISSED_VERSION_KEY)).toBe("4.10.0");
  });

  it("still hides the banner for the page session when localStorage access throws", () => {
    const originalDescriptor = Object.getOwnPropertyDescriptor(window, "localStorage");
    Object.defineProperty(window, "localStorage", {
      configurable: true,
      get() {
        throw new DOMException("Storage disabled", "SecurityError");
      },
    });
    try {
      const { rerender } = render(<UpdateBanner update={{ update_available: true, latest_version: "4.2.0" }} />);
      expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.2.0 is available. Run: refract update");

      fireEvent.click(screen.getByRole("button", { name: "Close update notice" }));
      expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();

      rerender(<UpdateBanner update={{ update_available: true, latest_version: "4.2.0" }} />);
      expect(screen.queryByRole("region", { name: "Update available" })).not.toBeInTheDocument();

      rerender(<UpdateBanner update={{ update_available: true, latest_version: "4.3.0" }} />);
      expect(screen.getByRole("region", { name: "Update available" })).toHaveTextContent("Refract 4.3.0 is available. Run: refract update");
    } finally {
      if (originalDescriptor) {
        Object.defineProperty(window, "localStorage", originalDescriptor);
      }
    }
  });
});
