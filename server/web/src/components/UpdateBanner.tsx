import { ArrowUpCircle, X } from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { UPDATE_VERSION_RE, type UpdateStatus } from "../api";

export const DISMISSED_VERSION_KEY = "refract.update.dismissedVersion";

type VersionTuple = readonly [number, number, number];

function parseVersion(value: string | null | undefined): VersionTuple | null {
  if (typeof value !== "string" || !UPDATE_VERSION_RE.test(value)) return null;
  const [major, minor, patch] = value.split(".").map(Number);
  return [major, minor, patch];
}

function compareVersions(a: VersionTuple, b: VersionTuple): number {
  for (let i = 0; i < 3; i += 1) {
    if (a[i] !== b[i]) return a[i] - b[i];
  }
  return 0;
}

function readDismissedVersion(): string | null {
  try {
    return window.localStorage.getItem(DISMISSED_VERSION_KEY);
  } catch {
    return null;
  }
}

function writeDismissedVersion(version: string): string {
  let nextVersion = version;
  const versionTuple = parseVersion(version);
  try {
    const stored = window.localStorage.getItem(DISMISSED_VERSION_KEY);
    const storedTuple = parseVersion(stored);
    if (stored && storedTuple && versionTuple && compareVersions(storedTuple, versionTuple) > 0) {
      nextVersion = stored;
    }
    window.localStorage.setItem(DISMISSED_VERSION_KEY, nextVersion);
  } catch {
    /* Storage may be unavailable; in-memory state still hides the banner for this page session. */
  }
  return nextVersion;
}

export type UpdateBannerProps = {
  update: UpdateStatus | null;
};

export function UpdateBanner({ update }: UpdateBannerProps) {
  const [dismissedVersion, setDismissedVersion] = useState<string | null>(() => readDismissedVersion());

  const version = update?.update_available ? update.latest_version : null;
  const latestTuple = parseVersion(version);
  if (!version || !latestTuple) return null;

  const dismissedTuple = parseVersion(dismissedVersion);
  if (dismissedTuple && compareVersions(latestTuple, dismissedTuple) <= 0) return null;

  const dismiss = () => {
    setDismissedVersion(writeDismissedVersion(version));
  };

  return (
    <section aria-label="Update available" className="shrink-0 border-b border-primary/20 bg-primary/8 text-foreground">
      <div className="mx-auto flex max-w-[1600px] items-center justify-between gap-3 px-4 py-2 sm:px-6">
        <div className="flex min-w-0 items-center gap-2">
          <ArrowUpCircle aria-hidden="true" className="size-4 shrink-0 text-primary" />
          <p className="text-sm">{`Refract ${version} is available. Run: refract update`}</p>
        </div>
        <Button variant="ghost" size="icon" className="size-7 shrink-0 max-sm:size-10" aria-label="Close update notice" onClick={dismiss}>
          <X aria-hidden="true" className="size-4" />
        </Button>
      </div>
    </section>
  );
}
