import { formatMiniAppError } from "./errors";

export type ErrorBannerProps = {
  error: unknown;
  hasData?: boolean;
  notFoundMessage?: string;
};

export function ErrorBanner({ error, hasData = false, notFoundMessage }: ErrorBannerProps) {
  if (!error) return null;
  const raw = formatMiniAppError(error);
  const message = notFoundMessage && raw === "Requested item was not found." ? notFoundMessage : raw;
  return (
    <div role="alert" className="callout callout-error">
      {hasData ? `Refresh failed: ${message}` : message}
    </div>
  );
}
