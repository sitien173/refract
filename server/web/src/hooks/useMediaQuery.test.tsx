import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useMediaQuery } from "./useMediaQuery";

afterEach(() => vi.unstubAllGlobals());

function stubMatchMedia(matches: boolean) {
  const listeners = new Set<() => void>();
  const state = { matches };
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      return state.matches;
    },
    media: query,
    addEventListener: (_type: string, listener: () => void) => listeners.add(listener),
    removeEventListener: (_type: string, listener: () => void) => listeners.delete(listener),
  }));
  return {
    set(next: boolean) {
      state.matches = next;
      for (const listener of listeners) listener();
    },
    listenerCount: () => listeners.size,
  };
}

it("returns true when matchMedia is not a function", () => {
  vi.stubGlobal("matchMedia", undefined);
  const { result } = renderHook(() => useMediaQuery("(min-width: 40rem)"));
  expect(result.current).toBe(true);
});

it("returns true when the query matches", () => {
  stubMatchMedia(true);
  const { result } = renderHook(() => useMediaQuery("(min-width: 40rem)"));
  expect(result.current).toBe(true);
});

it("returns false when the query does not match", () => {
  stubMatchMedia(false);
  const { result } = renderHook(() => useMediaQuery("(min-width: 40rem)"));
  expect(result.current).toBe(false);
});

it("updates when a change event fires and stops listening on unmount", () => {
  const media = stubMatchMedia(false);
  const { result, unmount } = renderHook(() => useMediaQuery("(min-width: 40rem)"));
  expect(result.current).toBe(false);
  act(() => media.set(true));
  expect(result.current).toBe(true);
  act(() => media.set(false));
  expect(result.current).toBe(false);
  unmount();
  expect(media.listenerCount()).toBe(0);
});
