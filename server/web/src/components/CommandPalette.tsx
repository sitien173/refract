import { type KeyboardEvent, useId, useState } from "react";
import { cn } from "@/lib/utils";
import type { BoardSummary, JobSummary } from "../api";
import { type PaletteItem, paletteItems } from "../lib/palette";
import { Dialog, DialogContent, DialogTitle } from "./ui/dialog";
import { Input } from "./ui/input";

export type CommandPaletteProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  boards: BoardSummary[];
  jobs: JobSummary[];
  onNavigate: (path: string) => void;
};

const LABEL = "Search pages, boards, repositories, and jobs";

/** The items are in group order, so each group is one run of items. */
function grouped(items: PaletteItem[]) {
  const groups: { name: PaletteItem["group"]; items: { item: PaletteItem; index: number }[] }[] = [];
  items.forEach((item, index) => {
    const last = groups.at(-1);
    if (last?.name === item.group) last.items.push({ item, index });
    else groups.push({ name: item.group, items: [{ item, index }] });
  });
  return groups;
}

type BodyProps = Pick<CommandPaletteProps, "boards" | "jobs"> & { onSelect: (href: string) => void };

/** A combobox over a listbox: the focus stays in the input, and `aria-activedescendant` names the active option. */
function PaletteBody({ boards, jobs, onSelect }: BodyProps) {
  const id = useId();
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const items = paletteItems(query, boards, jobs);
  // A refetch can shorten the list under the active index.
  const current = Math.min(active, items.length - 1);
  const optionId = (index: number) => `${id}-option-${index}`;
  const move = (index: number) => {
    setActive(index);
    document.getElementById(optionId(index))?.scrollIntoView?.({ block: "nearest" });
  };
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      move((current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length);
    } else if (event.key === "Enter") {
      event.preventDefault();
      const item = items[current];
      if (item) onSelect(item.href);
    }
  };
  return (
    <>
      <Input
        role="combobox"
        aria-label={LABEL}
        aria-expanded="true"
        aria-controls={`${id}-list`}
        aria-activedescendant={optionId(current)}
        aria-autocomplete="list"
        autoComplete="off"
        spellCheck={false}
        placeholder={LABEL}
        value={query}
        onChange={(event) => {
          setQuery(event.target.value);
          setActive(0);
        }}
        onKeyDown={onKeyDown}
      />
      <div id={`${id}-list`} role="listbox" aria-label="Results" className="flex h-80 min-h-0 flex-col gap-2 overflow-y-auto">
        {grouped(items).map((group) => (
          // biome-ignore lint/a11y/useSemanticElements: a listbox groups its options with role="group", not a fieldset.
          <div key={group.name} role="group" aria-label={group.name}>
            <div aria-hidden="true" className="px-2 py-1 text-xs font-medium text-muted-foreground">
              {group.name}
            </div>
            {group.items.map(({ item, index }) => (
              // biome-ignore lint/a11y/useKeyWithClickEvents: the input handles the keys for the active option.
              <div
                key={item.id}
                id={optionId(index)}
                role="option"
                tabIndex={-1}
                aria-selected={index === current}
                onClick={() => onSelect(item.href)}
                onPointerMove={() => setActive(index)}
                className={cn("cursor-pointer rounded-md px-2 py-1.5 text-sm break-words", index === current && "bg-selected")}
              >
                {item.label}
              </div>
            ))}
          </div>
        ))}
      </div>
    </>
  );
}

/** Goes to a page, board, repository, or loaded job. It changes nothing on the server. */
export function CommandPalette({ open, onOpenChange, boards, jobs, onNavigate }: CommandPaletteProps) {
  const select = (href: string) => {
    onOpenChange(false);
    onNavigate(href);
  };
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-lg gap-2 p-3">
        <DialogTitle className="sr-only">Command palette</DialogTitle>
        <PaletteBody boards={boards} jobs={jobs} onSelect={select} />
      </DialogContent>
    </Dialog>
  );
}
