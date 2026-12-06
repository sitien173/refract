import type * as React from "react";
import { Button } from "@/components/ui/button";
import type { CardDetailResponse, CardState } from "../api";
import { COLUMN_LABELS, formatRelativeTime, getProjectName } from "../lib/board";
import { jobLabel } from "../lib/jobs";

export type CardDetailProps = {
  detail?: CardDetailResponse | null;
  loading?: boolean;
  error?: { status?: number; message?: string } | string | null;
  onClose?: () => void;
  /** Without it the detail view stays read-only. */
  onMove?: (state: CardState) => void;
  moveBusy?: boolean;
  moveError?: string | null;
  onNavigate?: (path: string) => void;
  /** Shows the empty-selection placeholder when no card is selected. */
  empty?: boolean;
  /** Wraps content in a focusable `Card detail` region landmark for the split pane. */
  landmark?: boolean;
  detailRef?: React.Ref<HTMLElement>;
};

const isModifiedClick = (event: React.MouseEvent<HTMLAnchorElement>) => event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey;

export function CardDetail({
  detail = null,
  loading = false,
  error = null,
  onClose,
  onMove,
  moveBusy = false,
  moveError = null,
  onNavigate,
  empty = false,
  landmark = false,
  detailRef,
}: CardDetailProps) {
  const errorMessage = typeof error === "string" ? error : error?.message;
  const showMoveSection = Boolean(detail && onMove && detail.next_states.length > 0);

  const content =
    empty && !detail && !loading && !error ? (
      <p className="text-sm text-muted-foreground">Select a card to view its details.</p>
    ) : (
      <>
        <div className="flex items-start justify-between gap-2">
          {detail ? <h2 className="text-xl font-semibold tracking-tight break-all">{detail.card.title}</h2> : <h2 className="text-xl font-semibold tracking-tight">Card</h2>}
          {onClose ? (
            <Button type="button" variant="ghost" size="sm" onClick={onClose} aria-label="Close">
              Close
            </Button>
          ) : null}
        </div>

        {error && (
          <div role="alert" className="callout callout-error">
            {errorMessage ?? "Unable to load card."}
          </div>
        )}

        {loading && !detail && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading card…
          </p>
        )}

        {detail && (
          <>
            <div className="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
              <span className="font-medium text-foreground">{COLUMN_LABELS[detail.card.state]}</span>
              <span>•</span>
              <span>{getProjectName(detail.card.project_root)}</span>
            </div>

            {showMoveSection && onMove && (
              <section aria-label="Move card" className="flex flex-col gap-2">
                <h3 className="text-sm font-semibold">Move to</h3>
                <div className="flex flex-wrap gap-2">
                  {detail.next_states.map((state) => (
                    <Button key={state} type="button" variant="secondary" size="sm" disabled={moveBusy} onClick={() => onMove(state)}>
                      {COLUMN_LABELS[state]}
                    </Button>
                  ))}
                </div>
                {moveError && (
                  <div role="alert" className="callout callout-error">
                    {moveError}
                  </div>
                )}
              </section>
            )}

            {moveError && !showMoveSection && (
              <div role="alert" className="callout callout-error">
                {moveError}
              </div>
            )}

            <div className="whitespace-pre-wrap text-sm text-foreground">{detail.card.body}</div>

            {detail.jobs.length > 0 && (
              <section aria-label="Linked jobs" className="flex flex-col gap-2">
                <h3 className="text-sm font-semibold">Linked jobs</h3>
                <ul className="flex flex-col gap-2">
                  {detail.jobs.map((job) => {
                    const { title, meta } = jobLabel(job);
                    const href = `/dashboard/jobs/${encodeURIComponent(job.id)}`;
                    return (
                      <li key={job.id}>
                        {job.available ? (
                          <a
                            href={href}
                            onClick={(event) => {
                              if (!onNavigate || isModifiedClick(event)) return;
                              event.preventDefault();
                              onNavigate(href);
                            }}
                            className="flex flex-col gap-1 rounded-md border border-border p-2.5 text-[0.8125rem] hover:bg-muted/50"
                          >
                            <div className="flex items-center justify-between font-medium">
                              <span>{title}</span>
                              <span>{job.state ?? "unknown"}</span>
                            </div>
                            {meta ? <div className="text-muted-foreground">{meta}</div> : null}
                          </a>
                        ) : (
                          <div className="flex items-center justify-between rounded-md border border-border p-2.5 text-[0.8125rem] text-muted-foreground">
                            <span>{title}</span>
                            <span>unavailable</span>
                          </div>
                        )}
                      </li>
                    );
                  })}
                </ul>
              </section>
            )}

            <section aria-label="Timeline" className="flex flex-col gap-2">
              <h3 className="text-sm font-semibold">Timeline</h3>
              <ol className="flex flex-col gap-3">
                <li className="flex flex-col gap-0.5 text-[0.8125rem]">
                  <div className="flex items-center justify-between">
                    <span className="font-medium">Created</span>
                    <span className="text-muted-foreground">{formatRelativeTime(detail.card.created_at)}</span>
                  </div>
                </li>
                {detail.moves.map((move) => (
                  <li key={`${move.at}-${move.to_state}`} className="flex flex-col gap-0.5 text-[0.8125rem]">
                    <div className="flex items-center justify-between">
                      <span className="font-medium">Moved to {COLUMN_LABELS[move.to_state]}</span>
                      <span className="text-muted-foreground">{formatRelativeTime(move.at)}</span>
                    </div>
                    {move.note ? <p className="whitespace-pre-wrap text-muted-foreground">{move.note}</p> : null}
                  </li>
                ))}
              </ol>
            </section>
          </>
        )}
      </>
    );

  if (landmark) {
    return (
      <section ref={detailRef} tabIndex={-1} aria-label="Card detail" className="flex flex-col gap-4">
        {content}
      </section>
    );
  }

  return content;
}
