import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { CopyButton } from "./CopyButton";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("copies the text and announces it", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  render(<CopyButton text="7b1e0d44-5c3a" label="Copy session ID 7b1e0d44…" />);
  fireEvent.click(screen.getByRole("button", { name: "Copy session ID 7b1e0d44…" }));
  expect(await screen.findByText("Copied")).toBeInTheDocument();
  expect(writeText).toHaveBeenCalledWith("7b1e0d44-5c3a");
});

it("announces a failure when the clipboard is missing or rejects", async () => {
  vi.stubGlobal("navigator", {});
  const { unmount } = render(<CopyButton text="abc" label="Copy session ID abc" />);
  fireEvent.click(screen.getByRole("button", { name: "Copy session ID abc" }));
  expect(await screen.findByText("Copy failed")).toBeInTheDocument();
  unmount();

  vi.stubGlobal("navigator", { clipboard: { writeText: vi.fn().mockRejectedValue(new Error("denied")) } });
  render(<CopyButton text="abc" label="Copy session ID abc" />);
  fireEvent.click(screen.getByRole("button", { name: "Copy session ID abc" }));
  expect(await screen.findByText("Copy failed")).toBeInTheDocument();
});
