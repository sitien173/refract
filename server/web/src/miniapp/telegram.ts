export type TelegramThemeParams = {
  bg_color?: string;
  text_color?: string;
  hint_color?: string;
  link_color?: string;
  button_color?: string;
  button_text_color?: string;
  secondary_bg_color?: string;
  header_bg_color?: string;
  section_bg_color?: string;
  section_header_text_color?: string;
  section_separator_color?: string;
  subtitle_text_color?: string;
  destructive_text_color?: string;
  accent_text_color?: string;
};

export type TelegramWebApp = {
  initData: string;
  ready: () => void;
  expand: () => void;
  colorScheme?: "light" | "dark";
  themeParams?: TelegramThemeParams;
};

export type TelegramNamespace = {
  WebApp?: TelegramWebApp;
};

declare global {
  interface Window {
    Telegram?: TelegramNamespace;
  }
}

export function getTelegramWebApp(win: Window = window): TelegramWebApp | undefined {
  return win.Telegram?.WebApp;
}

export function getTelegramInitData(win: Window = window): string {
  const raw = win.Telegram?.WebApp?.initData;
  return typeof raw === "string" ? raw : "";
}

export function hasTelegramInitData(initData: string): boolean {
  return initData.trim().length > 0;
}

export function bootstrapTelegramWebApp(win: Window = window): TelegramWebApp | undefined {
  const webApp = getTelegramWebApp(win);
  if (!webApp) return undefined;
  webApp.ready();
  webApp.expand();
  if (webApp.colorScheme === "light" || webApp.colorScheme === "dark") {
    win.document.documentElement.dataset.tgColorScheme = webApp.colorScheme;
  }
  return webApp;
}
