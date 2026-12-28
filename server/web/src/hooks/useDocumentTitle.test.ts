import { renderHook } from "@testing-library/react";
import { beforeEach, expect, it } from "vitest";
import { useDocumentTitle } from "./useDocumentTitle";

beforeEach(() => {
  document.title = "Before";
});

it("shows the count in the title, the default title at zero, and restores the old title on unmount", () => {
  const { rerender, unmount } = renderHook((count: number) => useDocumentTitle(count), { initialProps: 2 });
  expect(document.title).toBe("(2) Refract");
  rerender(0);
  expect(document.title).toBe("Refract dashboard");
  rerender(1);
  expect(document.title).toBe("(1) Refract");
  unmount();
  expect(document.title).toBe("Before");
});
