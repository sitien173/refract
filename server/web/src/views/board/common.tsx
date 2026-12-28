import { ChevronRight } from "lucide-react";
import { type ComponentProps, type ReactNode, useEffect, useState } from "react";
import { CopyButton } from "../../components/CopyButton";
import { InAppLink as SharedInAppLink } from "../../components/InAppLink";
import { BADGE_TONE, Badge } from "../../components/ui/badge";
import { formatAgo, formatExact, type Tone } from "../../lib/board";
import { abbreviateId } from "../../lib/jobs";

/** A page section: a hairline above it, and no card, so nothing nests a card in a card. */
export const SECTION = "flex min-w-0 flex-col gap-4 border-t border-border pt-4";
export const HEADING = "text-lg font-semibold tracking-tight";
export const SUBHEADING = "text-base font-semibold";
export const SELECT = "min-h-10 w-full min-w-0 rounded-md border border-input bg-background px-2 text-sm";

export function StatusBadge({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <Badge tone={BADGE_TONE[tone]}>{children}</Badge>;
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

/** The shared in-app link with the accent color of the board pages. */
export function InAppLink({ className = "font-medium text-primary underline-offset-4 hover:underline", ...props }: ComponentProps<typeof SharedInAppLink>) {
  return <SharedInAppLink className={className} {...props} />;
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
