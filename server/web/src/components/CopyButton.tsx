import { Check, Copy } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";

const COPY_RESET_MS = 2000;

export type CopyState = "idle" | "copied" | "failed";

/**
 * Copies text to the clipboard and reports "copied" or "failed" for two seconds. A missing
 * clipboard API (an insecure origin or an old browser) reads as "failed" instead of throwing.
 */
export function useCopyToClipboard(): [CopyState, (text: string) => Promise<void>] {
  const [state, setState] = useState<CopyState>("idle");
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  const copy = async (text: string) => {
    let next: CopyState = "copied";
    try {
      const clipboard = typeof navigator === "undefined" ? undefined : navigator.clipboard;
      if (!clipboard) throw new Error("The clipboard is not available.");
      await clipboard.writeText(text);
    } catch {
      next = "failed";
    }
    setState(next);
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setState("idle"), COPY_RESET_MS);
  };
  return [state, copy];
}

const OUTCOME: Record<Exclude<CopyState, "idle">, string> = { copied: "Copied", failed: "Copy failed" };

export type CopyButtonProps = {
  text: string;
  /** The accessible name, such as "Copy session ID 7b1e0d44…". */
  label: string;
};

/** A small icon button that copies `text`; a polite live region announces the outcome. */
export function CopyButton({ text, label }: CopyButtonProps) {
  const [state, copy] = useCopyToClipboard();
  return (
    <>
      <Button variant="ghost" size="sm" aria-label={label} title={label} className="size-8 px-0 [&_svg]:size-4" onClick={() => copy(text)}>
        {state === "copied" ? <Check aria-hidden="true" /> : <Copy aria-hidden="true" />}
      </Button>
      <span aria-live="polite" className="sr-only">
        {state === "idle" ? "" : OUTCOME[state]}
      </span>
    </>
  );
}
