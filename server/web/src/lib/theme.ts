import { createContext, createElement, type ReactNode, useCallback, useContext, useEffect, useMemo, useState } from "react";

export const THEME_STORAGE_KEY = "refract-theme";
export const THEME_PREFERENCES = ["system", "light", "dark"] as const;

export type ThemePreference = (typeof THEME_PREFERENCES)[number];
export type ThemeStorageReader = Pick<Storage, "getItem">;
export type ThemeStorageWriter = Pick<Storage, "setItem" | "removeItem">;
export type ThemeStorage = ThemeStorageReader & ThemeStorageWriter;

function parseTheme(value: string | null | undefined): ThemePreference {
  if (value === "light" || value === "dark") return value;
  return "system";
}

function defaultStorage(): Storage | null {
  try {
    return typeof localStorage !== "undefined" ? localStorage : null;
  } catch {
    return null;
  }
}

export function readTheme(storage?: ThemeStorageReader | null): ThemePreference {
  try {
    const store = storage === undefined ? defaultStorage() : storage;
    if (!store) return "system";
    return parseTheme(store.getItem(THEME_STORAGE_KEY));
  } catch {
    return "system";
  }
}

export function writeTheme(theme: ThemePreference, storage?: ThemeStorageWriter | null): void {
  try {
    const store = storage === undefined ? defaultStorage() : storage;
    if (!store) return;
    if (theme === "light" || theme === "dark") store.setItem(THEME_STORAGE_KEY, theme);
    else store.removeItem(THEME_STORAGE_KEY);
  } catch {
    // Ignore storage errors so theme switching still applies for the current session.
  }
}

export function applyTheme(theme: ThemePreference, root?: HTMLElement | null): void {
  const target = root === undefined ? (typeof document !== "undefined" ? document.documentElement : null) : root;
  if (!target) return;
  if (theme === "light" || theme === "dark") target.setAttribute("data-theme", theme);
  else target.removeAttribute("data-theme");
}

export type ThemeContextValue = {
  theme: ThemePreference;
  setTheme: (theme: ThemePreference) => void;
};

export type ThemeProviderProps = {
  storage?: ThemeStorage | null;
  root?: HTMLElement | null;
  children?: ReactNode;
};

const ThemeContext = createContext<ThemeContextValue | null>(null);

function useManagedTheme(storage: ThemeStorage | null | undefined, root: HTMLElement | null | undefined, enabled: boolean): ThemeContextValue {
  const [theme, setThemeState] = useState<ThemePreference>(() => (enabled ? readTheme(storage) : "system"));

  useEffect(() => {
    if (!enabled) return;
    applyTheme(theme, root);
  }, [enabled, theme, root]);

  useEffect(() => {
    if (!enabled || storage !== undefined) return;
    const onStorage = (event: StorageEvent) => {
      if (event.key !== null && event.key !== THEME_STORAGE_KEY) return;
      const next = readTheme();
      setThemeState(next);
      applyTheme(next, root);
    };
    addEventListener("storage", onStorage);
    return () => removeEventListener("storage", onStorage);
  }, [enabled, storage, root]);

  const setTheme = useCallback(
    (next: ThemePreference) => {
      setThemeState(next);
      writeTheme(next, storage);
      applyTheme(next, root);
    },
    [storage, root],
  );

  return useMemo(() => ({ theme, setTheme }), [theme, setTheme]);
}

export function ThemeProvider({ storage, root, children }: ThemeProviderProps) {
  const value = useManagedTheme(storage, root, true);
  return createElement(ThemeContext.Provider, { value }, children);
}

/** Reads and updates the shared theme state from `ThemeProvider`, falling back to local state when rendered standalone or with overrides. */
export function useTheme(options?: { storage?: ThemeStorage | null; root?: HTMLElement | null }): ThemeContextValue {
  const context = useContext(ThemeContext);
  const storage = options?.storage;
  const root = options?.root;
  const useShared = context !== null && storage === undefined && root === undefined;
  const fallback = useManagedTheme(storage, root, !useShared);
  return useShared ? context : fallback;
}
