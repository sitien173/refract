import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Theme = typeof import("./theme");

let systemDark = false;
let listeners: Array<() => void> = [];
const stubSystem = (dark: boolean) => {
  systemDark = dark;
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      return query === "(prefers-color-scheme: dark)" && systemDark;
    },
    media: query,
    addEventListener: (_type: string, listener: () => void) => listeners.push(listener),
    removeEventListener() {},
  }));
};
const changeSystem = (dark: boolean) => {
  systemDark = dark;
  for (const listener of listeners) listener();
};
const throwingStorage = () => {
  const fail = () => {
    throw new Error("denied");
  };
  vi.stubGlobal("localStorage", { getItem: fail, setItem: fail, removeItem: fail, clear() {} });
};
const attribute = () => document.documentElement.getAttribute("data-theme");
// A fresh module per test: it subscribes to the system preference when it loads.
const load = (): Promise<Theme> => import("./theme");

beforeEach(() => {
  vi.resetModules();
  listeners = [];
  document.documentElement.removeAttribute("data-theme");
});
afterEach(() => {
  vi.unstubAllGlobals();
});

describe("theme choice", () => {
  it("is system without a stored choice, or with an unknown stored value", async () => {
    const { readThemeChoice } = await load();
    expect(readThemeChoice()).toBe("system");
    localStorage.setItem("refract.theme", "sepia");
    expect(readThemeChoice()).toBe("system");
  });

  it("follows a dark system preference with no attribute, and a light or unknown one with light", async () => {
    stubSystem(true);
    const dark = await load();
    document.documentElement.setAttribute("data-theme", "light");
    dark.applyThemeChoice("system");
    expect(attribute()).toBeNull();
    stubSystem(false);
    dark.applyThemeChoice("system");
    expect(attribute()).toBe("light");
    vi.stubGlobal("matchMedia", undefined);
    document.documentElement.removeAttribute("data-theme");
    dark.applyThemeChoice("system");
    expect(attribute()).toBe("light");
  });

  it("stores an explicit choice, sets the attribute, and reads it after a reload", async () => {
    stubSystem(true);
    const first = await load();
    first.applyThemeChoice("light");
    expect(attribute()).toBe("light");
    expect(localStorage.getItem("refract.theme")).toBe("light");
    vi.resetModules();
    expect((await load()).readThemeChoice()).toBe("light");
    first.applyThemeChoice("dark");
    expect(attribute()).toBe("dark");
    first.applyThemeChoice("system");
    expect(localStorage.getItem("refract.theme")).toBeNull();
  });

  it("applies the system preference and does not throw when localStorage throws", async () => {
    stubSystem(false);
    throwingStorage();
    const { readThemeChoice, applyThemeChoice } = await load();
    expect(readThemeChoice()).toBe("system");
    applyThemeChoice("system");
    expect(attribute()).toBe("light");
  });

  it("follows a system change only while the choice is system", async () => {
    stubSystem(false);
    const { applyThemeChoice } = await load();
    applyThemeChoice("system");
    changeSystem(true);
    expect(attribute()).toBeNull();
    changeSystem(false);
    expect(attribute()).toBe("light");
    applyThemeChoice("dark");
    changeSystem(true);
    changeSystem(false);
    expect(attribute()).toBe("dark");
  });

  it("keeps an explicit choice on a system change when localStorage throws", async () => {
    stubSystem(false);
    throwingStorage();
    const { applyThemeChoice } = await load();
    applyThemeChoice("dark");
    changeSystem(true);
    expect(attribute()).toBe("dark");
  });
});

describe("the inline no-flash script in index.html", () => {
  const html = readFileSync(resolve(process.cwd(), "index.html"), "utf8");
  const source = /<script>([\s\S]*?)<\/script>/.exec(html)?.[1] ?? "";
  const run = () => new Function(source)();

  it("comes before every stylesheet and module script", () => {
    const at = html.indexOf("<script>");
    expect(at).toBeGreaterThan(-1);
    expect(at).toBeLessThan(html.indexOf('<script type="module"'));
    expect(html.slice(0, at)).not.toMatch(/stylesheet|<style/);
  });

  it.each([
    [null, true, null],
    [null, false, "light"],
    ["light", true, "light"],
    ["dark", false, "dark"],
    ["sepia", false, "light"],
  ])("with stored %s and system dark %s sets data-theme %s", (stored, dark, expected) => {
    stubSystem(dark);
    if (stored) localStorage.setItem("refract.theme", stored);
    run();
    expect(attribute()).toBe(expected);
  });

  it("does not throw when localStorage or matchMedia is unavailable", () => {
    throwingStorage();
    vi.stubGlobal("matchMedia", undefined);
    expect(run).not.toThrow();
    expect(attribute()).toBe("light");
  });
});
