import { vi } from "vitest";

export const mockMotion = ({ reduced = false, transitions = true } = {}) => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("min-width: 40rem") || (reduced && query.includes("reduce")),
    media: query,
    addEventListener() {},
    removeEventListener() {},
  }));
  const start = vi.fn((update: () => void) => {
    update();
    return { finished: Promise.resolve() };
  });
  if (transitions) Object.assign(document, { startViewTransition: start });
  else Reflect.deleteProperty(document, "startViewTransition");
  return start;
};
