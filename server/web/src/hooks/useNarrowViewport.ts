import { useEffect, useState } from "react";

export const NARROW_MEDIA_QUERY = "(max-width: 1099px)";

export function readNarrowViewport(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia(NARROW_MEDIA_QUERY).matches;
}

export function useNarrowViewport(): boolean {
  const [isNarrow, setIsNarrow] = useState(readNarrowViewport);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const media = window.matchMedia(NARROW_MEDIA_QUERY);
    setIsNarrow(media.matches);
    const onChange = (event: MediaQueryListEvent) => setIsNarrow(event.matches);
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, []);

  return isNarrow;
}
