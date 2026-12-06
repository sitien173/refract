import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { KeyboardProvider } from "../keyboard";
import { SplitView } from "./SplitView";

function stubMatchMedia(initialMatches: boolean) {
  let matches = initialMatches;
  const listeners = new Set<(event: MediaQueryListEvent) => void>();
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      return matches;
    },
    media: query,
    addEventListener: (_type: string, cb: (event: MediaQueryListEvent) => void) => listeners.add(cb),
    removeEventListener: (_type: string, cb: (event: MediaQueryListEvent) => void) => listeners.delete(cb),
  }));
  return {
    setMatches(next: boolean) {
      matches = next;
      act(() => {
        for (const cb of listeners) cb({ matches: next, media: "(max-width: 1099px)" } as MediaQueryListEvent);
      });
    },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

it("renders list and detail side by side with a keyboard-resizable separator on wide viewports", () => {
  stubMatchMedia(false);
  render(
    <SplitView
      list={<p>List content</p>}
      detail={<p>Detail content</p>}
      hasDetail={true}
      listLabel="Job list"
      detailLabel="Job detail pane"
      resizeLabel="Resize job list and detail"
    />,
  );

  expect(screen.getByRole("region", { name: "Job list" })).toHaveTextContent("List content");
  expect(screen.getByRole("region", { name: "Job detail pane" })).toHaveTextContent("Detail content");

  const separator = screen.getByRole("separator", { name: "Resize job list and detail" });
  expect(separator).toHaveClass("bg-border");
  expect(separator).not.toHaveClass("bg-divider");
  const before = Number(separator.getAttribute("aria-valuenow"));
  act(() => {
    fireEvent.keyDown(separator, { key: "ArrowRight" });
  });
  expect(Number(separator.getAttribute("aria-valuenow"))).toBeGreaterThan(before);
});

it("shows only the list below 1100 px when no detail is open", () => {
  stubMatchMedia(true);
  render(<SplitView list={<p>List content</p>} detail={<p>Detail content</p>} hasDetail={false} listLabel="Job list" detailLabel="Job detail pane" />);

  expect(screen.getByRole("region", { name: "Job list" })).toBeVisible();
  expect(screen.queryByRole("region", { name: "Job detail pane" })).not.toBeInTheDocument();
  expect(screen.queryByRole("separator")).not.toBeInTheDocument();
});

it("covers the list with the detail pane below 1100 px and returns on Back button or Escape", () => {
  stubMatchMedia(true);
  const onCloseDetail = vi.fn();
  render(<SplitView list={<p>List content</p>} detail={<p>Detail content</p>} hasDetail={true} onCloseDetail={onCloseDetail} listLabel="Job list" detailLabel="Job detail pane" />);

  expect(screen.getByRole("region", { name: "Job detail pane" })).toBeVisible();
  expect(screen.queryByRole("region", { name: "Job list" })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Back to list" }));
  expect(onCloseDetail).toHaveBeenCalledTimes(1);

  fireEvent.keyDown(document, { key: "Escape" });
  expect(onCloseDetail).toHaveBeenCalledTimes(2);
});

it("does not close the narrow detail pane on Escape when a dialog is open", () => {
  stubMatchMedia(true);
  const onCloseDetail = vi.fn();
  render(
    <SplitView
      list={<p>List content</p>}
      detail={
        <div>
          <p>Detail content</p>
          <div role="dialog" aria-label="Confirm">
            Dialog
          </div>
        </div>
      }
      hasDetail={true}
      onCloseDetail={onCloseDetail}
    />,
  );

  fireEvent.keyDown(document, { key: "Escape" });
  expect(onCloseDetail).not.toHaveBeenCalled();
});

it("switches between split and narrow modes when viewport crosses 1100 px", () => {
  const media = stubMatchMedia(false);
  render(<SplitView list={<p>List content</p>} detail={<p>Detail content</p>} hasDetail={true} listLabel="Job list" detailLabel="Job detail pane" />);

  expect(screen.getByRole("separator")).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job list" })).toBeInTheDocument();

  media.setMatches(true);
  expect(screen.queryByRole("separator")).not.toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Job list" })).not.toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Job detail pane" })).toBeInTheDocument();
});

it("uses the shared KeyboardProvider listener for narrow Escape without adding a second document keydown listener", () => {
  stubMatchMedia(true);
  const addSpy = vi.spyOn(document, "addEventListener");
  const onCloseDetail = vi.fn();
  render(
    <KeyboardProvider scopes={["global"]}>
      <SplitView list={<p>List content</p>} detail={<p>Detail content</p>} hasDetail={true} onCloseDetail={onCloseDetail} listLabel="Job list" detailLabel="Job detail pane" />
    </KeyboardProvider>,
  );

  const keydownAdds = addSpy.mock.calls.filter(([type]) => type === "keydown").length;
  expect(keydownAdds).toBe(1);

  fireEvent.keyDown(document, { key: "Escape" });
  expect(onCloseDetail).toHaveBeenCalledTimes(1);
});
