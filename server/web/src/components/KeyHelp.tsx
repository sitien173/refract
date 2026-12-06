import { Button } from "@/components/ui/button";
import { Dialog, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BINDING_TABLES, SCOPE_LABELS, SCOPE_ORDER } from "../keyboard";

export type KeyHelpProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
};

export function KeyHelp({ open, onOpenChange }: KeyHelpProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] max-w-2xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogDescription>Press ? to open this list, or Esc to close.</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-4">
          {SCOPE_ORDER.map((scope) => {
            const headingId = `key-help-scope-${scope}`;
            return (
              <section key={scope} aria-labelledby={headingId} className="flex flex-col gap-1.5">
                <h3 id={headingId} className="text-sm font-semibold text-foreground">
                  {SCOPE_LABELS[scope]}
                </h3>
                <dl className="divide-y divide-divider rounded-md border border-divider bg-card">
                  {BINDING_TABLES[scope].map((binding) => (
                    <div key={binding.id} className="flex items-center justify-between gap-4 px-3 py-2 text-[0.8125rem]">
                      <dt className="text-card-foreground">{binding.description}</dt>
                      <dd className="shrink-0">
                        <kbd className="inline-block rounded-sm border border-border bg-secondary px-1.5 py-0.5 font-mono text-[0.8125rem] leading-none text-secondary-foreground">
                          {binding.keyLabel}
                        </kbd>
                      </dd>
                    </div>
                  ))}
                </dl>
              </section>
            );
          })}
        </div>
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="secondary" size="sm" />}>Close</DialogClose>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
