import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

export type BadgeTone = "neutral" | "running" | "success" | "warning" | "error";

const TONE_CLASS: Record<BadgeTone, string> = {
  neutral: "bg-muted text-foreground",
  running: "bg-primary/12 text-primary",
  success: "bg-success/12 text-success",
  warning: "bg-warning-surface text-warning-foreground",
  error: "bg-error-surface text-error-foreground",
};

/** The badge tone of each job and board tone name in `lib`. */
export const BADGE_TONE = {
  muted: "neutral",
  primary: "running",
  success: "success",
  warning: "warning",
  destructive: "error",
} as const satisfies Record<string, BadgeTone>;

/** A status word in a tinted pill; the word itself carries the meaning, so color is never the only cue. */
export function Badge({ tone, children, className }: { tone: BadgeTone; children: ReactNode; className?: string }) {
  return <span className={cn("inline-flex items-center rounded-full px-2 py-0.5 text-xs font-semibold", TONE_CLASS[tone], className)}>{children}</span>;
}
