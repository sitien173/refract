import { Autocomplete } from "@base-ui/react/autocomplete";
import { Search } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { type CardsResponse, DashboardApiError, getJob, type JobDetail } from "../api";
import { useBoardCards } from "../hooks/queries";
import { getBinding } from "../keyboard";
import { COLUMN_LABELS, cardHref, shortCardId } from "../lib/board";
import { type ThemePreference, useTheme } from "../lib/theme";
import { BOARD_PATH, JOBS_PATH, jobPath, LIVE_PATH } from "../router";

export type CommandPaletteProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onNavigate: (path: string) => void;
  onSelectTheme?: (theme: ThemePreference) => void;
  loadJob?: (id: string, signal?: AbortSignal) => Promise<JobDetail>;
  loadCards?: (project?: string, signal?: AbortSignal) => Promise<CardsResponse>;
};

type PaletteItem =
  | { id: string; kind: "view"; label: string; meta: string; href: string; keywords: string }
  | { id: string; kind: "card"; label: string; meta: string; href: string; keywords: string }
  | { id: string; kind: "theme"; label: string; meta: string; theme: ThemePreference; keywords: string }
  | { id: string; kind: "job"; label: string; meta: string; jobId: string; keywords: string };

type PaletteGroup = {
  label: string;
  items: PaletteItem[];
};

const VIEW_ITEMS: readonly PaletteItem[] = [
  {
    id: "view:live",
    kind: "view",
    label: getBinding("nav.live")?.description ?? "Go to Live",
    meta: getBinding("nav.live")?.keyLabel ?? "g l",
    href: LIVE_PATH,
    keywords: "live active view navigate",
  },
  {
    id: "view:jobs",
    kind: "view",
    label: getBinding("nav.jobs")?.description ?? "Go to Jobs",
    meta: getBinding("nav.jobs")?.keyLabel ?? "g j",
    href: JOBS_PATH,
    keywords: "jobs list view navigate",
  },
  {
    id: "view:board",
    kind: "view",
    label: getBinding("nav.board")?.description ?? "Go to Board",
    meta: getBinding("nav.board")?.keyLabel ?? "g b",
    href: BOARD_PATH,
    keywords: "board cards view navigate",
  },
];

const THEME_ITEMS: readonly PaletteItem[] = [
  { id: "theme:light", kind: "theme", label: "Set theme to Light", meta: "Theme", theme: "light", keywords: "theme light appearance" },
  { id: "theme:dark", kind: "theme", label: "Set theme to Dark", meta: "Theme", theme: "dark", keywords: "theme dark appearance" },
  { id: "theme:system", kind: "theme", label: "Set theme to System", meta: "Theme", theme: "system", keywords: "theme system default appearance" },
];

function matchesQuery(item: PaletteItem, tokens: readonly string[]): boolean {
  if (tokens.length === 0) return true;
  const haystack = `${item.label} ${item.meta} ${item.keywords}`.toLowerCase();
  return tokens.every((token) => haystack.includes(token));
}

const NON_JOB_QUERY_WORDS: ReadonlySet<string> = new Set(["live", "jobs", "board", "theme", "light", "dark", "system"]);

function extractJobQuery(trimmed: string): string {
  return trimmed.replace(/^(?:open\s+job|job)\s*:?\s+/i, "").trim();
}

function looksLikeJobId(trimmed: string): boolean {
  if (!trimmed || /\s/.test(trimmed)) return false;
  return !NON_JOB_QUERY_WORDS.has(trimmed.toLowerCase());
}

export function CommandPalette({ open, onOpenChange, onNavigate, onSelectTheme, loadJob = getJob, loadCards }: CommandPaletteProps) {
  const { setTheme } = useTheme();
  const [query, setQuery] = useState("");
  const [lookupError, setLookupError] = useState<string | null>(null);
  const [lookingUp, setLookingUp] = useState(false);
  const lookupSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const cardsQuery = useBoardCards("", { enabled: open, load: loadCards });
  const cards = cardsQuery.data?.cards ?? [];

  useEffect(() => {
    if (!open) {
      abortRef.current?.abort();
      abortRef.current = null;
      lookupSeqRef.current += 1;
      setQuery("");
      setLookupError(null);
      setLookingUp(false);
    }
  }, [open]);

  useEffect(
    () => () => {
      abortRef.current?.abort();
    },
    [],
  );

  const cardItems = useMemo<PaletteItem[]>(
    () =>
      cards.map((card) => ({
        id: `card:${card.id}`,
        kind: "card",
        label: card.title,
        meta: `${COLUMN_LABELS[card.state]} · ${shortCardId(card.id)}`,
        href: cardHref(card.id, card.project_id),
        keywords: `${card.id} ${card.project_root} card board`,
      })),
    [cards],
  );

  const groups = useMemo<PaletteGroup[]>(() => {
    const trimmed = query.trim();
    const tokens = trimmed ? trimmed.toLowerCase().split(/\s+/) : [];
    const next: PaletteGroup[] = [];

    const jobId = extractJobQuery(trimmed);
    const jobGroup: PaletteGroup | null = jobId
      ? {
          label: "Jobs",
          items: [
            {
              id: `job:${jobId}`,
              kind: "job",
              label: `Open job ${jobId}`,
              meta: "Job ID",
              jobId,
              keywords: jobId,
            },
          ],
        }
      : null;

    const jobFirst = Boolean(jobGroup && looksLikeJobId(trimmed));
    if (jobFirst && jobGroup) next.push(jobGroup);

    const matchedViews = VIEW_ITEMS.filter((item) => matchesQuery(item, tokens));
    if (matchedViews.length > 0) next.push({ label: "Views", items: matchedViews });

    const matchedCards = cardItems.filter((item) => matchesQuery(item, tokens));
    if (matchedCards.length > 0) next.push({ label: "Cards", items: matchedCards });

    const matchedThemes = THEME_ITEMS.filter((item) => matchesQuery(item, tokens));
    if (matchedThemes.length > 0) next.push({ label: "Theme", items: matchedThemes });

    if (!jobFirst && jobGroup) next.push(jobGroup);

    return next;
  }, [query, cardItems]);

  const runItem = async (item: PaletteItem) => {
    if (item.kind === "view" || item.kind === "card") {
      onOpenChange(false);
      onNavigate(item.href);
      return;
    }
    if (item.kind === "theme") {
      onOpenChange(false);
      (onSelectTheme ?? setTheme)(item.theme);
      return;
    }

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++lookupSeqRef.current;
    setLookingUp(true);
    setLookupError(null);
    try {
      const job = await loadJob(item.jobId, controller.signal);
      if (lookupSeqRef.current !== seq) return;
      setLookingUp(false);
      onOpenChange(false);
      onNavigate(jobPath(job.id));
    } catch (error) {
      if (lookupSeqRef.current !== seq || controller.signal.aborted) return;
      setLookingUp(false);
      if (error instanceof DashboardApiError && error.status === 404) {
        setLookupError("No job matches this ID");
      } else {
        setLookupError(error instanceof Error ? error.message : "Unable to look up job.");
      }
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-lg gap-3 p-4">
        <DialogHeader className="sr-only">
          <DialogTitle>Command palette</DialogTitle>
          <DialogDescription>Jump to a view, open a job by ID, open a card by title, or set the theme.</DialogDescription>
        </DialogHeader>
        <Autocomplete.Root
          inline
          open
          autoHighlight="always"
          items={groups}
          filter={null}
          value={query}
          onValueChange={(nextValue, details) => {
            if (details.reason === "item-press") return;
            setQuery(nextValue);
            setLookupError(null);
          }}
          itemToStringValue={(item: PaletteItem) => item.label}
        >
          <div className="flex items-center gap-2 rounded-md border border-input bg-card px-3 focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-ring">
            <Search aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" />
            <Autocomplete.Input
              aria-label="Command palette"
              placeholder="Jump to view, job ID, card title, or theme…"
              className="h-9 w-full min-w-0 bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground"
            />
          </div>
          {lookingUp && (
            <p role="status" className="px-1 text-[0.8125rem] text-muted-foreground">
              Looking up job…
            </p>
          )}
          {lookupError && (
            <div role="alert" className="callout callout-error">
              {lookupError}
            </div>
          )}
          <Autocomplete.Empty className="px-3 py-4 text-center text-[0.8125rem] text-muted-foreground">No matching commands.</Autocomplete.Empty>
          <Autocomplete.List className="max-h-80 overflow-y-auto">
            {(group: PaletteGroup) => (
              <Autocomplete.Group key={group.label} items={group.items} className="pb-1">
                <Autocomplete.GroupLabel className="px-2 py-1.5 text-[0.8125rem] font-semibold text-muted-foreground">{group.label}</Autocomplete.GroupLabel>
                <Autocomplete.Collection>
                  {(item: PaletteItem) => (
                    <Autocomplete.Item
                      key={item.id}
                      value={item}
                      onClick={() => void runItem(item)}
                      className="group flex cursor-default items-center justify-between gap-3 rounded-sm px-2.5 py-2 text-sm text-popover-foreground outline-none select-none data-highlighted:bg-primary data-highlighted:text-primary-foreground"
                    >
                      <span className="min-w-0 truncate">{item.label}</span>
                      <span className="shrink-0 font-mono text-[0.8125rem] text-muted-foreground group-data-highlighted:text-primary-foreground">{item.meta}</span>
                    </Autocomplete.Item>
                  )}
                </Autocomplete.Collection>
              </Autocomplete.Group>
            )}
          </Autocomplete.List>
        </Autocomplete.Root>
      </DialogContent>
    </Dialog>
  );
}
