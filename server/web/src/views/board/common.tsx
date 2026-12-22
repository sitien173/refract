import { ChevronRight } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { CopyButton } from "../../components/CopyButton";
import { formatAgo, formatExact, type Tone } from "../../lib/board";
import { abbreviateId } from "../../lib/jobs";

export const SECTION = "flex min-w-0 flex-col gap-4 rounded-lg bg-card p-4 shadow-card sm:p-5";
export const HEADING = "text-lg font-semibold tracking-tight";
export const SUBHEADING = "text-base font-semibold";
export const SELECT = "min-h-10 w-full min-w-0 rounded-md border border-input bg-background px-2 text-sm";

const TONE_CLASS: Record<Tone, string> = {
  success: "bg-success/12 text-success",
  destructive: "bg-error-surface text-error-foreground",
  warning: "bg-warning-surface text-warning-foreground",
  primary: "bg-primary/12 text-primary",
  muted: "bg-muted text-foreground",
};

/** A status word in a tinted pill; the word itself carries the meaning, so color is never the only cue. */
export function StatusBadge({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <span className={`inline-flex items-center rounded-full px-2 py-0.5 text-xs font-semibold ${TONE_CLASS[tone]}`}>{children}</span>;
}

export function Alert({ message }: { message: string | null | undefined }) {
  return message ? (
    <p role="alert" className="callout callout-error">
      {message}
    </p>
  ) : null;
}

/** The current time, refreshed every minute so relative times stay true while the page is open. */
export function useNow(intervalMs = 60_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs]);
  return now;
}

/** "5 minutes ago" with the exact time on hover and in `dateTime`. */
export function RelativeTime({ iso, now, className }: { iso: string | null | undefined; now: number; className?: string }) {
  if (!iso) return <span className={className}>Unknown</span>;
  return (
    <time dateTime={iso} title={formatExact(iso)} className={className}>
      {formatAgo(iso, now)}
    </time>
  );
}

export function InAppLink({
  href,
  onNavigate,
  className,
  children,
  ...rest
}: {
  href: string;
  onNavigate: (path: string) => void;
  className?: string;
  children: ReactNode;
  "aria-label"?: string;
}) {
  return (
    <a
      href={href}
      aria-label={rest["aria-label"]}
      className={className ?? "font-medium text-primary underline-offset-4 hover:underline"}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
        e.preventDefault();
        onNavigate(href);
      }}
    >
      {children}
    </a>
  );
}

/** A worker session ID in full with a Copy button, or "Not recorded". */
export function SessionValue({ id }: { id: string | null | undefined }) {
  if (!id) return <span>Not recorded</span>;
  return (
    <span className="flex min-w-0 items-center gap-1">
      <span className="min-w-0 font-mono text-sm break-all">{id}</span>
      <CopyButton text={id} label={`Copy session ID ${abbreviateId(id)}`} />
    </span>
  );
}

/** A chevron that turns when its Collapsible trigger is open. */
export function Chevron() {
  return <ChevronRight aria-hidden="true" className="transcript-chevron size-4 shrink-0" />;
}
