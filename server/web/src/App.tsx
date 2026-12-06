import { useCallback, useEffect, useState } from "react";
import { flushSync } from "react-dom";
import { CommandPalette } from "./components/CommandPalette";
import { KeyHelp } from "./components/KeyHelp";
import { Sidebar } from "./components/Sidebar";
import { ThemeToggle } from "./components/ThemeToggle";
import { useServerEvents } from "./hooks/useServerEvents";
import { KeyboardProvider, scopesForView, useKeyboardScope } from "./keyboard";
import { ThemeProvider } from "./lib/theme";
import { applyBookmarkRule, BOARD_PATH, bookmarkRedirectPath, type DashboardTab, type DashboardView, JOBS_PATH, LIVE_PATH, readRoute, tabUrl } from "./router";
import { BoardPage } from "./views/BoardView";
import { JobsView } from "./views/JobsView";
import { LiveView } from "./views/LiveView";

const VIEW_TITLES: Record<DashboardView, string> = {
  live: "Live",
  jobs: "Jobs",
  board: "Board",
};

/** Runs a user-initiated update inside a View Transition when the browser supports it and motion is allowed. */
function withViewTransition(update: () => void) {
  const canAnimate = typeof document.startViewTransition === "function" && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (canAnimate) document.startViewTransition(() => flushSync(update));
  else update();
}

function GlobalKeyBindings({ onNavigate, onOpenPalette, onOpenHelp }: { onNavigate: (path: string) => void; onOpenPalette: () => void; onOpenHelp: () => void }) {
  useKeyboardScope({
    "palette.open": onOpenPalette,
    "help.open": onOpenHelp,
    "nav.live": () => onNavigate(LIVE_PATH),
    "nav.jobs": () => onNavigate(JOBS_PATH),
    "nav.board": () => onNavigate(BOARD_PATH),
  });
  return null;
}

export function App() {
  const [route, setRoute] = useState(() => readRoute(applyBookmarkRule()));
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);

  const navigate = useCallback((path: string, { replace = false } = {}) => {
    const resolved = new URL(path, location.origin);
    const redirected = bookmarkRedirectPath(resolved);
    const nextPath = redirected ?? `${resolved.pathname}${resolved.search}${resolved.hash}`;
    if (replace) history.replaceState({}, "", nextPath);
    else history.pushState({}, "", nextPath);
    setRoute(readRoute(new URL(nextPath, location.origin)));
  }, []);

  useServerEvents();

  useEffect(() => {
    const onPopState = () => {
      setRoute(readRoute(applyBookmarkRule()));
    };
    addEventListener("popstate", onPopState);
    return () => removeEventListener("popstate", onPopState);
  }, []);

  const changeTab = useCallback((tab: DashboardTab) => {
    withViewTransition(() => {
      const url = tabUrl(new URL(location.href), tab);
      history.replaceState({}, "", url);
      setRoute(readRoute(url));
    });
  }, []);

  const changeFilter = useCallback((key: string, value: string) => {
    const url = new URL(location.href);
    if (value) url.searchParams.set(key, value);
    else url.searchParams.delete(key);
    url.searchParams.delete("cursor");
    const redirected = bookmarkRedirectPath(url);
    const nextPath = redirected ?? `${url.pathname}${url.search}${url.hash}`;
    history.replaceState({}, "", nextPath);
    setRoute(readRoute(new URL(nextPath, location.origin)));
  }, []);

  return (
    <ThemeProvider>
      <KeyboardProvider scopes={scopesForView(route.view)} isDialogOpen={() => paletteOpen || helpOpen}>
        <GlobalKeyBindings onNavigate={navigate} onOpenPalette={() => setPaletteOpen(true)} onOpenHelp={() => setHelpOpen(true)} />
        <div className="flex h-screen min-w-[900px] overflow-hidden bg-background text-foreground">
          <Sidebar current={route.view} onNavigate={navigate} onOpenPalette={() => setPaletteOpen(true)} onOpenHelp={() => setHelpOpen(true)} />
          <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
            <header className="flex h-11 shrink-0 items-center justify-between gap-4 border-b border-divider bg-card px-4">
              <h1 className="text-base font-semibold tracking-tight">{VIEW_TITLES[route.view]}</h1>
              <ThemeToggle />
            </header>
            <main className="flex min-h-0 flex-1 flex-col overflow-hidden">
              {route.view === "board" ? (
                <BoardPage project={route.filters.project ?? ""} cardId={route.cardId} onProjectChange={(value) => changeFilter("project", value)} onNavigate={navigate} />
              ) : route.view === "live" ? (
                <LiveView jobId={route.jobId} tab={route.tab} onNavigate={navigate} onTabChange={changeTab} />
              ) : (
                <JobsView jobId={route.jobId} filters={route.filters} tab={route.tab} onNavigate={navigate} onFilter={changeFilter} onTabChange={changeTab} />
              )}
            </main>
          </div>
        </div>
        <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} onNavigate={navigate} />
        <KeyHelp open={helpOpen} onOpenChange={setHelpOpen} />
      </KeyboardProvider>
    </ThemeProvider>
  );
}
