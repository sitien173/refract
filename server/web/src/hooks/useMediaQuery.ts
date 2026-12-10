import { useSyncExternalStore } from "react";

/** Tracks a CSS media query. Returns true when `matchMedia` is unavailable, so the desktop layout is the fallback. */
export function useMediaQuery(query: string): boolean {
  const subscribe = (onChange: () => void) => {
    if (typeof matchMedia !== "function") return () => {};
    const list = matchMedia(query);
    list.addEventListener("change", onChange);
    return () => list.removeEventListener("change", onChange);
  };
  const getSnapshot = () => (typeof matchMedia === "function" ? matchMedia(query).matches : true);
  return useSyncExternalStore(subscribe, getSnapshot, () => true);
}
