import { act, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createQueryWrapper } from "../test/query";
import { MiniApp } from "./MiniApp";
import { mountMiniApp } from "./main";

describe("mini app bootstrap", () => {
  afterEach(() => {
    delete window.Telegram;
    delete document.documentElement.dataset.tgColorScheme;
  });

  it("calls Telegram WebApp ready() and expand() before rendering the app", () => {
    const events: string[] = [];
    window.Telegram = {
      WebApp: {
        initData: "",
        colorScheme: "dark",
        ready: () => events.push("ready"),
        expand: () => events.push("expand"),
      },
    };

    const container = document.createElement("div");
    document.body.appendChild(container);
    let root: ReturnType<typeof mountMiniApp> | null = null;
    try {
      act(() => {
        root = mountMiniApp(container, window, { onRender: () => events.push("render") });
      });

      expect(events[0]).toBe("ready");
      expect(events[1]).toBe("expand");
      expect(events.indexOf("render")).toBeGreaterThan(1);
      expect(document.documentElement.dataset.tgColorScheme).toBe("dark");
    } finally {
      act(() => {
        root?.unmount();
      });
      container.remove();
    }
  });

  it("shows an open-from-Telegram message and makes no API call when initData is empty", () => {
    const fetcher = vi.fn();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp fetcher={fetcher as typeof fetch} />
      </Wrapper>,
    );

    expect(screen.getByRole("heading", { name: /open.*telegram/i })).toBeInTheDocument();
    expect(screen.getByText(/must be opened from telegram/i)).toBeInTheDocument();
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("treats whitespace-only initData as empty and makes no API call", () => {
    window.Telegram = {
      WebApp: {
        initData: "   ",
        ready: vi.fn(),
        expand: vi.fn(),
      },
    };
    const fetcher = vi.fn();
    const Wrapper = createQueryWrapper();

    render(
      <Wrapper>
        <MiniApp fetcher={fetcher as typeof fetch} />
      </Wrapper>,
    );

    expect(screen.getByText(/must be opened from telegram/i)).toBeInTheDocument();
    expect(fetcher).not.toHaveBeenCalled();
  });
});
