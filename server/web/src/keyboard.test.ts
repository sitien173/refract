import { cleanup, fireEvent, render } from "@testing-library/react";
import { createElement, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  ALL_BINDINGS,
  BINDING_TABLES,
  type BoardLaneGrid,
  createKeyboardController,
  getBinding,
  hasOpenDialog,
  hasOpenMenu,
  isEditableElement,
  type KeyBindingId,
  KeyboardProvider,
  type KeyHandlers,
  type KeyScope,
  moveBoardSelection,
  SCOPE_ORDER,
  SEQUENCE_TIMEOUT_MS,
  scopesForView,
  useKeyboardScope,
} from "./keyboard";

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  document.body.innerHTML = "";
  vi.restoreAllMocks();
  vi.useRealTimers();
});

function setupController(scopes: readonly KeyScope[], handlers: KeyHandlers, extra?: { isDialogOpen?: () => boolean }) {
  let activeScopes = scopes;
  const controller = createKeyboardController({
    getScopes: () => activeScopes,
    getHandler: (id) => handlers[id],
    isDialogOpen: extra?.isDialogOpen,
  });
  return {
    setScopes(next: readonly KeyScope[]) {
      activeScopes = next;
    },
    dispose: controller.dispose,
  };
}

describe("binding tables", () => {
  it("defines one binding table per DESIGN.md scope with every documented shortcut", () => {
    expect(SCOPE_ORDER).toEqual(["global", "list", "jobs", "detail", "board"]);
    expect(BINDING_TABLES.global.map((b) => b.id)).toEqual(["palette.open", "help.open", "nav.live", "nav.jobs", "nav.board", "escape"]);
    expect(BINDING_TABLES.list.map((b) => b.id)).toEqual(["list.next", "list.prev", "list.focusDetail"]);
    expect(BINDING_TABLES.jobs.map((b) => b.id)).toEqual(["jobs.search"]);
    expect(BINDING_TABLES.detail.map((b) => b.id)).toEqual([
      "detail.tab.transcript",
      "detail.tab.prompt",
      "detail.tab.result",
      "detail.tab.metadata",
      "detail.cancel",
      "detail.retry",
      "detail.answer",
    ]);
    expect(BINDING_TABLES.board.map((b) => b.id)).toEqual(["board.prevColumn", "board.nextColumn", "board.nextCard", "board.prevCard", "board.open", "board.move"]);
    expect(ALL_BINDINGS).toHaveLength(SCOPE_ORDER.reduce((sum, scope) => sum + BINDING_TABLES[scope].length, 0));
    expect(getBinding("nav.live")?.keyLabel).toBe("g l");
    expect(getBinding("nav.jobs")?.keyLabel).toBe("g j");
    expect(getBinding("nav.board")?.keyLabel).toBe("g b");
    expect(getBinding("palette.open")?.mod).toBe(true);
  });

  it("selects the active scopes for Live, Jobs, and Board views", () => {
    expect(scopesForView("live")).toEqual(["detail", "list", "global"]);
    expect(scopesForView("live", { hasDetail: false })).toEqual(["list", "global"]);
    expect(scopesForView("jobs")).toEqual(["detail", "jobs", "list", "global"]);
    expect(scopesForView("jobs", { hasDetail: false })).toEqual(["jobs", "list", "global"]);
    expect(scopesForView("board")).toEqual(["board", "global"]);
  });
});

describe("ignore rules", () => {
  it("ignores keys when another handler already called preventDefault", () => {
    const onNext = vi.fn();
    const { dispose } = setupController(["list", "global"], { "list.next": onNext });
    try {
      const event = new KeyboardEvent("keydown", { key: "j", bubbles: true, cancelable: true });
      event.preventDefault();
      document.dispatchEvent(event);
      expect(onNext).not.toHaveBeenCalled();
    } finally {
      dispose();
    }
  });

  it("ignores keys with Ctrl, Alt, or Meta except Ctrl+K and Cmd+K", () => {
    const onPalette = vi.fn();
    const onCancel = vi.fn();
    const onRetry = vi.fn();
    const onTab1 = vi.fn();
    const onNext = vi.fn();
    const { dispose } = setupController(["detail", "list", "global"], {
      "palette.open": onPalette,
      "detail.cancel": onCancel,
      "detail.retry": onRetry,
      "detail.tab.transcript": onTab1,
      "list.next": onNext,
    });
    try {
      fireEvent.keyDown(document, { key: "c", ctrlKey: true });
      fireEvent.keyDown(document, { key: "c", metaKey: true });
      fireEvent.keyDown(document, { key: "r", ctrlKey: true });
      fireEvent.keyDown(document, { key: "r", metaKey: true });
      fireEvent.keyDown(document, { key: "1", altKey: true });
      fireEvent.keyDown(document, { key: "j", ctrlKey: true });
      fireEvent.keyDown(document, { key: "k", altKey: true });
      fireEvent.keyDown(document, { key: "k", ctrlKey: true, shiftKey: true });
      fireEvent.keyDown(document, { key: "k", metaKey: true, altKey: true });

      expect(onCancel).not.toHaveBeenCalled();
      expect(onRetry).not.toHaveBeenCalled();
      expect(onTab1).not.toHaveBeenCalled();
      expect(onNext).not.toHaveBeenCalled();
      expect(onPalette).not.toHaveBeenCalled();

      const ctrlK = new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(ctrlK);
      expect(onPalette).toHaveBeenCalledTimes(1);
      expect(ctrlK.defaultPrevented).toBe(true);

      const cmdK = new KeyboardEvent("keydown", { key: "K", metaKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(cmdK);
      expect(onPalette).toHaveBeenCalledTimes(2);
      expect(cmdK.defaultPrevented).toBe(true);
    } finally {
      dispose();
    }
  });

  it("ignores keys while the IME is composing text", () => {
    const onNext = vi.fn();
    const onPalette = vi.fn();
    const { dispose } = setupController(["list", "global"], { "list.next": onNext, "palette.open": onPalette });
    try {
      const composing = new KeyboardEvent("keydown", { key: "j", isComposing: true, bubbles: true, cancelable: true });
      document.dispatchEvent(composing);
      const imeKeyCode = new KeyboardEvent("keydown", { key: "j", keyCode: 229, bubbles: true, cancelable: true });
      document.dispatchEvent(imeKeyCode);
      const composingCtrlK = new KeyboardEvent("keydown", { key: "k", ctrlKey: true, isComposing: true, bubbles: true, cancelable: true });
      document.dispatchEvent(composingCtrlK);
      expect(onNext).not.toHaveBeenCalled();
      expect(onPalette).not.toHaveBeenCalled();
    } finally {
      dispose();
    }
  });

  it("ignores every key including Ctrl+K and Cmd+K when focus is in an input, textarea, select, or contenteditable", () => {
    const onNext = vi.fn();
    const onHelp = vi.fn();
    const onPalette = vi.fn();
    const { dispose } = setupController(["list", "global"], {
      "list.next": onNext,
      "help.open": onHelp,
      "palette.open": onPalette,
    });
    const wrapper = document.createElement("div");
    const input = document.createElement("input");
    const textarea = document.createElement("textarea");
    const select = document.createElement("select");
    const option = document.createElement("option");
    option.value = "a";
    option.textContent = "A";
    select.appendChild(option);
    const editable = document.createElement("div");
    editable.setAttribute("contenteditable", "true");
    const editableChild = document.createElement("span");
    editableChild.textContent = "Editable child";
    editable.appendChild(editableChild);
    wrapper.append(input, textarea, select, editable);
    document.body.appendChild(wrapper);

    try {
      for (const target of [input, textarea, select, editableChild]) {
        expect(isEditableElement(target)).toBe(true);
        fireEvent.keyDown(target, { key: "j" });
        fireEvent.keyDown(target, { key: "?" });
        const ctrlK = new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true, cancelable: true });
        target.dispatchEvent(ctrlK);
        expect(ctrlK.defaultPrevented).toBe(false);
        const cmdK = new KeyboardEvent("keydown", { key: "k", metaKey: true, bubbles: true, cancelable: true });
        target.dispatchEvent(cmdK);
        expect(cmdK.defaultPrevented).toBe(false);
      }

      input.focus();
      fireEvent.keyDown(document, { key: "k", ctrlKey: true });
      fireEvent.keyDown(document, { key: "j" });

      expect(onNext).not.toHaveBeenCalled();
      expect(onHelp).not.toHaveBeenCalled();
      expect(onPalette).not.toHaveBeenCalled();
    } finally {
      dispose();
    }
  });

  it("ignores keys when a dialog or alertdialog is open in the DOM or via predicate", () => {
    const onNext = vi.fn();
    const onHelp = vi.fn();
    const onPalette = vi.fn();
    const onEscape = vi.fn();
    let predicateOpen = false;
    const { dispose } = setupController(
      ["list", "global"],
      { "list.next": onNext, "help.open": onHelp, "palette.open": onPalette, escape: onEscape },
      { isDialogOpen: () => predicateOpen },
    );
    try {
      const dialog = document.createElement("div");
      dialog.setAttribute("role", "dialog");
      document.body.appendChild(dialog);
      expect(hasOpenDialog()).toBe(true);
      fireEvent.keyDown(document, { key: "j" });
      fireEvent.keyDown(document, { key: "?" });
      fireEvent.keyDown(document, { key: "k", ctrlKey: true });
      fireEvent.keyDown(document, { key: "Escape" });

      dialog.setAttribute("role", "alertdialog");
      expect(hasOpenDialog()).toBe(true);
      fireEvent.keyDown(document, { key: "j" });

      dialog.remove();
      expect(hasOpenDialog()).toBe(false);
      predicateOpen = true;
      fireEvent.keyDown(document, { key: "j" });

      expect(onNext).not.toHaveBeenCalled();
      expect(onHelp).not.toHaveBeenCalled();
      expect(onPalette).not.toHaveBeenCalled();
      expect(onEscape).not.toHaveBeenCalled();

      predicateOpen = false;
      fireEvent.keyDown(document, { key: "j" });
      expect(onNext).toHaveBeenCalledTimes(1);
    } finally {
      dispose();
    }
  });

  it("does not block keys for a closing dialog or an input inside a closing dialog", () => {
    const onRetry = vi.fn();
    const { dispose } = setupController(["detail", "global"], { "detail.retry": onRetry });
    try {
      const closingDialog = document.createElement("div");
      closingDialog.setAttribute("role", "dialog");
      closingDialog.setAttribute("data-closed", "");
      closingDialog.setAttribute("data-ending-style", "");
      const input = document.createElement("input");
      closingDialog.appendChild(input);
      document.body.appendChild(closingDialog);
      input.focus();

      expect(hasOpenDialog()).toBe(false);
      expect(isEditableElement(input)).toBe(false);
      fireEvent.keyDown(document, { key: "r" });
      expect(onRetry).toHaveBeenCalledTimes(1);
    } finally {
      dispose();
    }
  });

  it("ignores keys when an open menu popup is present and resumes when it is closing", () => {
    const onMove = vi.fn();
    const onNext = vi.fn();
    const { dispose } = setupController(["board", "global"], { "board.move": onMove, "board.nextCard": onNext });
    try {
      const menu = document.createElement("div");
      menu.setAttribute("role", "menu");
      document.body.appendChild(menu);

      expect(hasOpenMenu()).toBe(true);
      fireEvent.keyDown(document, { key: "m" });
      fireEvent.keyDown(document, { key: "j" });
      expect(onMove).not.toHaveBeenCalled();
      expect(onNext).not.toHaveBeenCalled();

      menu.setAttribute("data-closed", "");
      expect(hasOpenMenu()).toBe(false);
      fireEvent.keyDown(document, { key: "j" });
      expect(onNext).toHaveBeenCalledTimes(1);
    } finally {
      dispose();
    }
  });
});

describe("board grid selection", () => {
  const multiLaneGrid: readonly BoardLaneGrid[] = [
    [["a1", "a2"], [], ["a3"], ["a4"]],
    [["b1"], ["b2"], [], []],
  ];

  it("reports empty boards and selects the first visible card when none is selected", () => {
    expect(moveBoardSelection([[[], []]], null, "nextCard")).toEqual({ reason: "No cards to select" });
    expect(moveBoardSelection(multiLaneGrid, null, "nextCard")).toEqual({ cardId: "a1" });
    expect(moveBoardSelection(multiLaneGrid, null, "prevColumn")).toEqual({ cardId: "a1" });
  });

  it("moves vertically within a column and across lanes, announcing at column ends", () => {
    expect(moveBoardSelection(multiLaneGrid, "a1", "nextCard")).toEqual({ cardId: "a2" });
    expect(moveBoardSelection(multiLaneGrid, "a2", "nextCard")).toEqual({ cardId: "b1" });
    expect(moveBoardSelection(multiLaneGrid, "b1", "nextCard")).toEqual({ reason: "Already at the last card in this column" });

    expect(moveBoardSelection(multiLaneGrid, "b1", "prevCard")).toEqual({ cardId: "a2" });
    expect(moveBoardSelection(multiLaneGrid, "a2", "prevCard")).toEqual({ cardId: "a1" });
    expect(moveBoardSelection(multiLaneGrid, "a1", "prevCard")).toEqual({ reason: "Already at the first card in this column" });
  });

  it("moves across columns preferring the current lane, reaching sparse other-lane columns, and announcing at board edges", () => {
    // Lane 0 col 0 (a2, row 1) -> col 1 is empty in lane 0 but lane 1 has b2 (row 0, clamped)
    expect(moveBoardSelection(multiLaneGrid, "a2", "nextColumn")).toEqual({ cardId: "b2" });
    // From lane 1 col 1 (b2) -> col 2 has a3 in lane 0
    expect(moveBoardSelection(multiLaneGrid, "b2", "nextColumn")).toEqual({ cardId: "a3" });
    // From lane 0 col 2 (a3) -> col 3 has a4 in lane 0
    expect(moveBoardSelection(multiLaneGrid, "a3", "nextColumn")).toEqual({ cardId: "a4" });
    expect(moveBoardSelection(multiLaneGrid, "a4", "nextColumn")).toEqual({ reason: "Already at the last column" });

    // Back left from a4 -> a3 -> b2 -> b1 (prefers current lane 1 in col 0!)
    expect(moveBoardSelection(multiLaneGrid, "a4", "prevColumn")).toEqual({ cardId: "a3" });
    expect(moveBoardSelection(multiLaneGrid, "a3", "prevColumn")).toEqual({ cardId: "b2" });
    expect(moveBoardSelection(multiLaneGrid, "b2", "prevColumn")).toEqual({ cardId: "b1" });
    expect(moveBoardSelection(multiLaneGrid, "b1", "prevColumn")).toEqual({ reason: "Already at the first column" });
  });
});

describe("g sequences and timeout", () => {
  it("dispatches g l, g j, and g b within 1000 ms without firing single-key j", () => {
    const onLive = vi.fn();
    const onJobs = vi.fn();
    const onBoard = vi.fn();
    const onNext = vi.fn();
    const { dispose } = setupController(["list", "global"], {
      "nav.live": onLive,
      "nav.jobs": onJobs,
      "nav.board": onBoard,
      "list.next": onNext,
    });
    try {
      fireEvent.keyDown(document, { key: "g" });
      vi.advanceTimersByTime(SEQUENCE_TIMEOUT_MS - 1);
      fireEvent.keyDown(document, { key: "l" });
      expect(onLive).toHaveBeenCalledTimes(1);

      fireEvent.keyDown(document, { key: "g" });
      vi.advanceTimersByTime(500);
      fireEvent.keyDown(document, { key: "j" });
      expect(onJobs).toHaveBeenCalledTimes(1);
      expect(onNext).not.toHaveBeenCalled();

      fireEvent.keyDown(document, { key: "g" });
      fireEvent.keyDown(document, { key: "b" });
      expect(onBoard).toHaveBeenCalledTimes(1);
    } finally {
      dispose();
    }
  });

  it("expires a pending g prefix after 1000 ms so a later j runs list.next", () => {
    const onJobs = vi.fn();
    const onNext = vi.fn();
    const { dispose } = setupController(["list", "global"], {
      "nav.jobs": onJobs,
      "list.next": onNext,
    });
    try {
      fireEvent.keyDown(document, { key: "g" });
      vi.advanceTimersByTime(SEQUENCE_TIMEOUT_MS);
      fireEvent.keyDown(document, { key: "j" });
      expect(onJobs).not.toHaveBeenCalled();
      expect(onNext).toHaveBeenCalledTimes(1);
    } finally {
      dispose();
    }
  });

  it("clears a pending g sequence on an unmatched second key without firing that key's action", () => {
    const onCancel = vi.fn();
    const onJobs = vi.fn();
    const onNext = vi.fn();
    const { dispose } = setupController(["detail", "list", "global"], {
      "detail.cancel": onCancel,
      "nav.jobs": onJobs,
      "list.next": onNext,
    });
    try {
      fireEvent.keyDown(document, { key: "g" });
      fireEvent.keyDown(document, { key: "c" });
      expect(onCancel).not.toHaveBeenCalled();
      expect(onJobs).not.toHaveBeenCalled();

      fireEvent.keyDown(document, { key: "j" });
      expect(onNext).toHaveBeenCalledTimes(1);
    } finally {
      dispose();
    }
  });
});

function ListKeyChild({ onNext }: { onNext: () => void }) {
  useKeyboardScope({ "list.next": onNext });
  return null;
}

function GlobalHelpChild({ onHelp }: { onHelp: () => void }) {
  useKeyboardScope({ "help.open": onHelp });
  return null;
}

function ProviderHarness({ onNext, onHelp }: { onNext: () => void; onHelp: () => void }) {
  const [view, setView] = useState<"jobs" | "board">("jobs");
  return createElement(
    KeyboardProvider,
    { scopes: scopesForView(view) },
    createElement(GlobalHelpChild, { onHelp }),
    createElement(ListKeyChild, { onNext }),
    createElement("button", { type: "button", onClick: () => setView("board") }, "Switch"),
  );
}

describe("scope selection and listener lifecycle", () => {
  it("dispatches only bindings belonging to currently active scopes", () => {
    const calls: KeyBindingId[] = [];
    const handlers: KeyHandlers = {
      "jobs.search": () => {
        calls.push("jobs.search");
      },
      "list.next": () => {
        calls.push("list.next");
      },
      "detail.cancel": () => {
        calls.push("detail.cancel");
      },
      "board.move": () => {
        calls.push("board.move");
      },
      "board.nextCard": () => {
        calls.push("board.nextCard");
      },
    };
    const { setScopes, dispose } = setupController(scopesForView("live"), handlers);
    try {
      fireEvent.keyDown(document, { key: "/" });
      fireEvent.keyDown(document, { key: "m" });
      fireEvent.keyDown(document, { key: "j" });
      fireEvent.keyDown(document, { key: "c" });
      expect(calls).toEqual(["list.next", "detail.cancel"]);

      calls.length = 0;
      setScopes(scopesForView("jobs"));
      fireEvent.keyDown(document, { key: "/" });
      expect(calls).toEqual(["jobs.search"]);

      calls.length = 0;
      setScopes(scopesForView("board"));
      fireEvent.keyDown(document, { key: "/" });
      fireEvent.keyDown(document, { key: "c" });
      fireEvent.keyDown(document, { key: "j" });
      fireEvent.keyDown(document, { key: "m" });
      expect(calls).toEqual(["board.nextCard", "board.move"]);
    } finally {
      dispose();
    }
  });

  it("leaves defaultPrevented false when a handler returns false", () => {
    const { dispose } = setupController(["list", "global"], {
      "list.focusDetail": () => false,
    });
    try {
      const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
      document.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(false);
    } finally {
      dispose();
    }
  });

  it("attaches one document keydown listener in KeyboardProvider and removes it on unmount", () => {
    const addSpy = vi.spyOn(document, "addEventListener");
    const removeSpy = vi.spyOn(document, "removeEventListener");
    const onNext = vi.fn();
    const onHelp = vi.fn();

    const { getByRole, unmount } = render(createElement(ProviderHarness, { onNext, onHelp }));
    const keydownAdds = () => addSpy.mock.calls.filter(([type]) => type === "keydown").length;
    const keydownRemoves = () => removeSpy.mock.calls.filter(([type]) => type === "keydown").length;

    expect(keydownAdds()).toBe(1);
    expect(keydownRemoves()).toBe(0);

    fireEvent.keyDown(document, { key: "?" });
    fireEvent.keyDown(document, { key: "j" });
    expect(onHelp).toHaveBeenCalledTimes(1);
    expect(onNext).toHaveBeenCalledTimes(1);

    fireEvent.click(getByRole("button", { name: "Switch" }));
    expect(keydownAdds()).toBe(1);
    fireEvent.keyDown(document, { key: "j" });
    expect(onNext).toHaveBeenCalledTimes(1);

    unmount();
    expect(keydownRemoves()).toBe(1);
  });
});
