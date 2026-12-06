import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ALL_BINDINGS, BINDING_TABLES, SCOPE_LABELS, SCOPE_ORDER } from "../keyboard";
import { settle } from "../test/async";
import { KeyHelp } from "./KeyHelp";

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("renders nothing when closed", () => {
  render(<KeyHelp open={false} onOpenChange={vi.fn()} />);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("lists every scope and every binding from the keyboard binding tables", () => {
  render(<KeyHelp open={true} onOpenChange={vi.fn()} />);
  const dialog = screen.getByRole("dialog", { name: "Keyboard shortcuts" });
  expect(dialog).toBeInTheDocument();

  for (const scope of SCOPE_ORDER) {
    const section = within(dialog).getByRole("region", { name: SCOPE_LABELS[scope] });
    for (const binding of BINDING_TABLES[scope]) {
      expect(within(section).getByText(binding.description)).toBeInTheDocument();
      expect(within(section).getByText(binding.keyLabel)).toBeInTheDocument();
    }
  }
  expect(ALL_BINDINGS.length).toBeGreaterThan(0);
});

function KeyHelpFocusHarness() {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button type="button" onClick={() => setOpen(true)}>
        Trigger
      </button>
      <KeyHelp open={open} onOpenChange={setOpen} />
    </div>
  );
}

it("moves focus into the dialog on open and returns focus to the prior element on Escape or Close", async () => {
  render(<KeyHelpFocusHarness />);
  const trigger = screen.getByRole("button", { name: "Trigger" });
  trigger.focus();
  expect(trigger).toHaveFocus();

  fireEvent.click(trigger);
  await settle(20);
  const dialog = screen.getByRole("dialog", { name: "Keyboard shortcuts" });
  expect(dialog.contains(document.activeElement)).toBe(true);

  fireEvent.keyDown(document.activeElement ?? dialog, { key: "Escape" });
  await settle(20);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(trigger).toHaveFocus();

  fireEvent.click(trigger);
  await settle(20);
  fireEvent.click(screen.getByRole("button", { name: "Close" }));
  await settle(20);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(trigger).toHaveFocus();
});
