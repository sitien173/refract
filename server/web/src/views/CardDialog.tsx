import { useRef } from "react";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import type { CardDetailResponse, CardState } from "../api";
import { CardDetail } from "./CardDetail";

export type CardDialogProps = {
  open: boolean;
  detail?: CardDetailResponse | null;
  loading?: boolean;
  error?: { status?: number; message?: string } | string | null;
  onClose?: () => void;
  /** Without it the dialog stays read-only. */
  onMove?: (state: CardState) => void;
  moveBusy?: boolean;
  moveError?: string | null;
  onNavigate?: (path: string) => void;
  announcementText?: string;
  announcementSeq?: number;
};

export function CardDialog({
  open,
  detail,
  loading = false,
  error = null,
  onClose,
  onMove,
  moveBusy = false,
  moveError = null,
  onNavigate,
  announcementText = "",
  announcementSeq = 0,
}: CardDialogProps) {
  const initialSeqRef = useRef(announcementSeq);
  const prevOpenRef = useRef(open);

  if (!prevOpenRef.current && open) {
    initialSeqRef.current = announcementSeq;
  }
  prevOpenRef.current = open;

  const isNewAnnouncement = announcementSeq !== initialSeqRef.current;

  return (
    <Dialog
      open={open}
      onOpenChange={(isOpen) => {
        if (!isOpen) {
          onClose?.();
        }
      }}
    >
      <DialogContent className="max-h-[85vh] max-w-lg overflow-y-auto">
        <DialogTitle className="sr-only">Card detail</DialogTitle>
        <div role="status" aria-live="polite" aria-atomic="true" className="sr-only" aria-label="Announcements">
          <span key={announcementSeq}>{isNewAnnouncement ? announcementText : ""}</span>
        </div>
        <CardDetail detail={detail} loading={loading} error={error} onClose={onClose} onMove={onMove} moveBusy={moveBusy} moveError={moveError} onNavigate={onNavigate} />
      </DialogContent>
    </Dialog>
  );
}
