export type ThemeChoice = "dark" | "light" | "system";

export const THEME_STORAGE_KEY = "refract.theme";

const DARK_QUERY = "(prefers-color-scheme: dark)";

// The choice of this page load, for a browser that refuses to read storage.
let sessionChoice: ThemeChoice = "system";

export function readThemeChoice(): ThemeChoice {
  try {
    const stored = window.localStorage.getItem(THEME_STORAGE_KEY);
    return stored === "dark" || stored === "light" ? stored : "system";
  } catch {
    return sessionChoice;
  }
}

/** The `data-theme` value of a choice, or null for the dark `@theme` default. The script in index.html applies the same rule. */
function resolveTheme(choice: ThemeChoice): "dark" | "light" | null {
  if (choice !== "system") return choice;
  return window.matchMedia?.(DARK_QUERY).matches ? null : "light";
}

function setThemeAttribute(choice: ThemeChoice): void {
  const theme = resolveTheme(choice);
  if (theme) document.documentElement.setAttribute("data-theme", theme);
  else document.documentElement.removeAttribute("data-theme");
}

/** Shows the theme and stores it; System is stored as no value. */
export function applyThemeChoice(choice: ThemeChoice): void {
  sessionChoice = choice;
  try {
    if (choice === "system") window.localStorage.removeItem(THEME_STORAGE_KEY);
    else window.localStorage.setItem(THEME_STORAGE_KEY, choice);
  } catch {
    // Without storage the choice lasts until the page reloads.
  }
  setThemeAttribute(choice);
}

// Subscribed at load, not in a component, so the login page follows the system too.
window.matchMedia?.(DARK_QUERY).addEventListener("change", () => {
  if (readThemeChoice() === "system") setThemeAttribute("system");
});
