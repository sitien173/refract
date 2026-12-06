import { act, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { NARROW_MEDIA_QUERY, readNarrowViewport, useNarrowViewport } from "./useNarrowViewport";

function stubMatchMedia(initialMatches: boolean) {
  let matches = initialMatches;
  const listeners = new Set<(event: MediaQueryListEvent) => void>();
  const addEventListener = vi.fn((_type: string, cb: (event: MediaQueryListEvent) => void) => {
    listeners.add(cb);
  });
  const removeEventListener = vi.fn((_type: string, cb: (event: MediaQueryListEvent) => void) => {
    listeners.delete(cb);
  });
  vi.stubGlobal(
    "matchMedia",
    vi.fn((query: string) => ({
      get matches() {
        return query === NARROW_MEDIA_QUERY ? matches : false;
      },
      media: query,
      addEventListener,
      removeEventListener,
    })),
  );
  return {
    addEventListener,
    removeEventListener,
    setMatches(next: boolean) {
      matches = next;
      act(() => {
        for (const cb of listeners) cb({ matches: next, media: NARROW_MEDIA_QUERY } as MediaQueryListEvent);
      });
    },
  };
}

function Probe() {
  const narrow = useNarrowViewport();
  return <output aria-label="Narrow state">{narrow ? "narrow" : "wide"}</output>;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

it("reads false when matchMedia is unavailable", () => {
  vi.stubGlobal("matchMedia", undefined);
  expect(readNarrowViewport()).toBe(false);
  render(<Probe />);
  expect(screen.getByRole("status", { name: "Narrow state" })).toHaveTextContent("wide");
});

it("tracks the 1100 px breakpoint across initial read, change events, and unmount", () => {
  const media = stubMatchMedia(true);
  expect(readNarrowViewport()).toBe(true);

  const { unmount } = render(<Probe />);
  expect(screen.getByRole("status", { name: "Narrow state" })).toHaveTextContent("narrow");
  expect(media.addEventListener).toHaveBeenCalledWith("change", expect.any(Function));

  media.setMatches(false);
  expect(screen.getByRole("status", { name: "Narrow state" })).toHaveTextContent("wide");

  media.setMatches(true);
  expect(screen.getByRole("status", { name: "Narrow state" })).toHaveTextContent("narrow");

  unmount();
  expect(media.removeEventListener).toHaveBeenCalledWith("change", expect.any(Function));
});
